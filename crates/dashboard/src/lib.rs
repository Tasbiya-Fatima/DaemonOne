//! `daemonone-dashboard` — the Ratatui terminal UI.
//!
//! Screens: Overview, Devices, Resources, Projects, Services, Search, Tasks,
//! Sync. All data comes from the local SQLite registry (so it works offline
//! and shows last-known data for unavailable devices); the Tasks screen sends
//! real signed requests through `daemonone-sync`.
//!
//! The module split is: `app` (state + key handling + data loading) and `ui`
//! (pure rendering).

mod app;
mod ui;

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use daemonone_core::Result;
use daemonone_sync::SyncContext;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use app::App;

/// Run the dashboard until the user quits. Blocking: call it from
/// `spawn_blocking` when inside an async context.
///
/// `daemon_running` tells the UI whether the local daemon is up (so it can warn
/// that displayed data is only last-known).
pub fn run(
    ctx: Arc<SyncContext>,
    handle: tokio::runtime::Handle,
    daemon_running: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let result = event_loop(&mut terminal, App::new(ctx, handle, daemon_running));

    // Always restore the terminal, even after an error.
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    result
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    mut app: App,
) -> Result<()> {
    loop {
        app.poll_task_results();
        terminal.draw(|f| ui::draw(f, &mut app))?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    app.on_key(key);
                }
            }
        }
        // Loading happens after the first frame so the "Loading…" state is shown.
        if app.needs_reload(Instant::now()) {
            app.reload();
        }
        if app.quit {
            return Ok(());
        }
    }
}
