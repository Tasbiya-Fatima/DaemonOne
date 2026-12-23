//! `daemonone-transport` — the custom peer protocol.
//!
//! Wire format: one request and one response per TCP connection, each a
//! 4-byte big-endian length prefix followed by a JSON [`Envelope`]
//! (see `daemonone-security`). Requests are signed by the caller, responses are
//! signed by the callee and echo the request nonce, so a client can verify
//! *who* answered and that the answer belongs to *its* request.
//!
//! The [`Server`] only authenticates (signature, freshness, replay). Whether
//! the authenticated sender is *allowed* to do something is decided by the
//! [`RequestHandler`] supplied by the daemon.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use daemonone_core::protocol::{Request, Response};
use daemonone_core::time::now;
use daemonone_core::{Error, Result};
use daemonone_security::{Envelope, Identity, NonceCache};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::time::timeout;
use tracing::{debug, warn};

/// Largest accepted frame (a snapshot with many files can be a few MB).
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> Result<()> {
    if data.len() > MAX_FRAME {
        return Err(Error::Transport(format!("frame too large ({} bytes)", data.len())));
    }
    w.write_all(&(data.len() as u32).to_be_bytes()).await?;
    w.write_all(data).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(Error::Transport(format!("peer announced oversized frame ({n} bytes)")));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Who sent an authenticated request.
#[derive(Debug, Clone)]
pub struct VerifiedSender {
    pub device_id: String,
    pub name: String,
    pub addr: SocketAddr,
}

#[async_trait]
pub trait RequestHandler: Send + Sync + 'static {
    async fn handle(&self, sender: &VerifiedSender, request: Request) -> Response;
}

pub struct Server {
    identity: Arc<Identity>,
    name: String,
    handler: Arc<dyn RequestHandler>,
    nonces: NonceCache,
    max_skew: i64,
    io_timeout: Duration,
}

impl Server {
    pub fn new(
        identity: Arc<Identity>,
        name: String,
        handler: Arc<dyn RequestHandler>,
        max_skew_secs: i64,
    ) -> Arc<Server> {
        Arc::new(Server {
            identity,
            name,
            handler,
            nonces: NonceCache::new(max_skew_secs * 2 + 10),
            max_skew: max_skew_secs,
            io_timeout: Duration::from_secs(10),
        })
    }

    /// Accept connections until `shutdown` fires. At most 64 run concurrently.
    pub async fn serve(self: Arc<Self>, listener: TcpListener, mut shutdown: watch::Receiver<bool>) {
        let limit = Arc::new(Semaphore::new(64));
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, addr)) => {
                        let Ok(permit) = limit.clone().try_acquire_owned() else {
                            debug!(%addr, "too many concurrent connections, dropping");
                            continue;
                        };
                        let me = self.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(e) = me.handle_conn(stream, addr).await {
                                debug!(%addr, "connection rejected/failed: {e}");
                            }
                        });
                    }
                    Err(e) => {
                        warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
        debug!("peer server stopped");
    }

    async fn handle_conn(&self, mut stream: TcpStream, addr: SocketAddr) -> Result<()> {
        let frame = timeout(self.io_timeout, read_frame(&mut stream))
            .await
            .map_err(|_| Error::Transport("timed out reading request".into()))??;
        let env: Envelope = serde_json::from_slice(&frame)?;

        // Authentication: signature, freshness, replay.
        env.verify_signature()?;
        env.check_fresh(self.max_skew)?;
        if !self.nonces.check_and_insert(&env.sender_id, &env.nonce, now()) {
            return Err(Error::Security("replayed request".into()));
        }

        let sender = VerifiedSender {
            device_id: env.sender_id.clone(),
            name: env.sender_name.clone(),
            addr,
        };
        let response = match serde_json::from_str::<Request>(&env.body) {
            Ok(req) => self.handler.handle(&sender, req).await,
            Err(e) => Response::Error { code: "bad_request".into(), message: e.to_string() },
        };
        let body = serde_json::to_string(&response)?;
        let reply = self.identity.sign(&self.name, body, Some(env.nonce.clone()));
        write_frame(&mut stream, &serde_json::to_vec(&reply)?).await
    }
}

/// Outgoing side.
#[derive(Clone)]
pub struct Client {
    identity: Arc<Identity>,
    name: String,
    timeout: Duration,
    max_skew: i64,
}

impl Client {
    pub fn new(identity: Arc<Identity>, name: String, timeout: Duration, max_skew_secs: i64) -> Client {
        Client { identity, name, timeout, max_skew: max_skew_secs }
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    pub fn local_id(&self) -> &str {
        self.identity.device_id()
    }

    /// Send `req` to `addr` (`host:port`). If `expected_peer` is given the
    /// answer must be signed by that device id. Returns the response plus the
    /// id and name of whoever signed it.
    pub async fn call(
        &self,
        addr: &str,
        expected_peer: Option<&str>,
        req: &Request,
    ) -> Result<(Response, String, String)> {
        self.call_with_timeout(addr, expected_peer, req, self.timeout).await
    }

    pub async fn call_with_timeout(
        &self,
        addr: &str,
        expected_peer: Option<&str>,
        req: &Request,
        total: Duration,
    ) -> Result<(Response, String, String)> {
        let body = serde_json::to_string(req)?;
        let env = self.identity.sign(&self.name, body, None);
        let nonce = env.nonce.clone();
        let payload = serde_json::to_vec(&env)?;

        let exchange = async {
            let mut stream = TcpStream::connect(addr).await?;
            write_frame(&mut stream, &payload).await?;
            let frame = read_frame(&mut stream).await?;
            Ok::<Vec<u8>, Error>(frame)
        };
        let frame = timeout(total, exchange)
            .await
            .map_err(|_| Error::Transport(format!("timed out talking to {addr}")))?
            .map_err(|e| Error::Transport(format!("{addr}: {e}")))?;

        let reply: Envelope = serde_json::from_slice(&frame)?;
        reply.verify_signature()?;
        if reply.nonce != nonce {
            return Err(Error::Security("response does not match request".into()));
        }
        reply.check_fresh(self.max_skew.max(total.as_secs() as i64))?;
        if let Some(expected) = expected_peer {
            if reply.sender_id != expected {
                return Err(Error::Security(format!(
                    "peer identity mismatch: expected {}…, got {}…",
                    &expected[..expected.len().min(12)],
                    &reply.sender_id[..reply.sender_id.len().min(12)]
                )));
            }
        }
        let response: Response = serde_json::from_str(&reply.body)?;
        Ok((response, reply.sender_id, reply.sender_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::protocol::PeerHello;
    use daemonone_core::model::DeviceInfo;

    struct Echo {
        id: String,
    }

    #[async_trait]
    impl RequestHandler for Echo {
        async fn handle(&self, sender: &VerifiedSender, request: Request) -> Response {
            match request {
                Request::Ping => Response::Pong(PeerHello {
                    device: DeviceInfo {
                        id: self.id.clone(),
                        name: format!("saw-{}", &sender.device_id[..8]),
                        hostname: "".into(),
                        os: "".into(),
                        os_version: "".into(),
                        arch: "".into(),
                        version: "".into(),
                    },
                    listen_port: 0,
                    protocol: 1,
                }),
                _ => Response::Error { code: "nope".into(), message: "unsupported".into() },
            }
        }
    }

    async fn start_server() -> (String, String, watch::Sender<bool>) {
        let identity = Arc::new(Identity::generate());
        let id = identity.device_id().to_string();
        let server = Server::new(identity, "srv".into(), Arc::new(Echo { id: id.clone() }), 120);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, rx) = watch::channel(false);
        tokio::spawn(server.serve(listener, rx));
        (addr, id, tx)
    }

    fn client() -> Client {
        Client::new(Arc::new(Identity::generate()), "cli".into(), Duration::from_secs(5), 120)
    }

    #[tokio::test]
    async fn frame_roundtrip() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        write_frame(&mut a, b"hello").await.unwrap();
        assert_eq!(read_frame(&mut b).await.unwrap(), b"hello");
    }

    #[tokio::test]
    async fn oversized_frame_header_is_refused() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(u32::MAX).to_be_bytes()).await.unwrap();
        assert!(read_frame(&mut b).await.is_err());
    }

    #[tokio::test]
    async fn authenticated_ping_roundtrip_and_identity_binding() {
        let (addr, server_id, _stop) = start_server().await;
        let c = client();
        let (resp, who, _name) = c.call(&addr, Some(&server_id), &Request::Ping).await.unwrap();
        assert_eq!(who, server_id);
        match resp {
            Response::Pong(h) => assert!(h.device.name.starts_with("saw-")),
            other => panic!("unexpected {other:?}"),
        }
        // Expecting a different peer id must fail even though the server is alive.
        let wrong = Identity::generate();
        let err = c.call(&addr, Some(wrong.device_id()), &Request::Ping).await.unwrap_err();
        assert!(err.to_string().contains("identity mismatch"));
    }

    #[tokio::test]
    async fn garbage_and_unsigned_input_get_no_answer() {
        let (addr, _id, _stop) = start_server().await;
        let mut s = TcpStream::connect(&addr).await.unwrap();
        write_frame(&mut s, b"{\"not\":\"an envelope\"}").await.unwrap();
        // server closes without a reply
        assert!(read_frame(&mut s).await.is_err());
    }

    #[tokio::test]
    async fn replayed_request_is_dropped() {
        let (addr, _id, _stop) = start_server().await;
        let id = Identity::generate();
        let env = id.sign("x", serde_json::to_string(&Request::Ping).unwrap(), None);
        let payload = serde_json::to_vec(&env).unwrap();

        let mut s1 = TcpStream::connect(&addr).await.unwrap();
        write_frame(&mut s1, &payload).await.unwrap();
        assert!(read_frame(&mut s1).await.is_ok());

        let mut s2 = TcpStream::connect(&addr).await.unwrap();
        write_frame(&mut s2, &payload).await.unwrap();
        assert!(read_frame(&mut s2).await.is_err(), "replay must not be answered");
    }

    #[tokio::test]
    async fn tampered_request_is_dropped() {
        let (addr, _id, _stop) = start_server().await;
        let id = Identity::generate();
        let mut env = id.sign("x", serde_json::to_string(&Request::Ping).unwrap(), None);
        env.body = serde_json::to_string(&Request::ListTasks).unwrap();
        let mut s = TcpStream::connect(&addr).await.unwrap();
        write_frame(&mut s, &serde_json::to_vec(&env).unwrap()).await.unwrap();
        assert!(read_frame(&mut s).await.is_err());
    }

    #[tokio::test]
    async fn connection_refused_is_a_clean_error() {
        let c = client();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        drop(l);
        assert!(c.call(&addr, None, &Request::Ping).await.is_err());
    }
}
