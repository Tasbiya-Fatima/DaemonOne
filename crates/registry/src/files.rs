//! Data layer: file and directory *metadata* (name, path, size, mtime).
//! File contents are never read or copied.

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use daemonone_core::config::ScanConfig;
use daemonone_core::model::FileMeta;
use daemonone_core::time::now;

/// Breadth-first walk of `roots`, bounded by `max_depth` and `max_entries`.
/// Hidden entries, ignored names and symlinks are skipped.
pub fn collect_files(roots: &[PathBuf], cfg: &ScanConfig) -> Vec<FileMeta> {
    let stamp = now();
    let mut out: Vec<FileMeta> = Vec::new();
    let mut queue: VecDeque<(PathBuf, usize)> = roots.iter().cloned().map(|r| (r, 0)).collect();

    'outer: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || cfg.ignore.iter().any(|i| *i == name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified_at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let path = entry.path();
            out.push(FileMeta {
                path: path.display().to_string(),
                name,
                is_dir: ft.is_dir(),
                size_bytes: if ft.is_dir() { 0 } else { meta.len() },
                modified_at,
                updated_at: stamp,
            });
            if out.len() >= cfg.max_entries {
                break 'outer;
            }
            if ft.is_dir() && depth + 1 < cfg.max_depth {
                queue.push_back((path, depth + 1));
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_metadata_and_respects_limits() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("README.md"), "hello").unwrap();
        fs::create_dir_all(tmp.path().join("target")).unwrap();
        fs::write(tmp.path().join("target/big.bin"), "x").unwrap();
        fs::write(tmp.path().join(".secret"), "x").unwrap();

        let cfg = ScanConfig::default();
        let files = collect_files(&[tmp.path().to_path_buf()], &cfg);
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"main.rs"));
        assert!(names.contains(&"README.md"));
        assert!(names.contains(&"src"));
        assert!(!names.contains(&"big.bin"), "ignored dir must be skipped");
        assert!(!names.contains(&".secret"), "hidden files must be skipped");
        let readme = files.iter().find(|f| f.name == "README.md").unwrap();
        assert_eq!(readme.size_bytes, 5);
        assert!(!readme.is_dir);
        assert!(readme.modified_at > 0);

        let capped = collect_files(&[tmp.path().to_path_buf()], &ScanConfig { max_entries: 1, ..cfg.clone() });
        assert_eq!(capped.len(), 1);
        let shallow = collect_files(&[tmp.path().to_path_buf()], &ScanConfig { max_depth: 1, ..cfg });
        assert!(shallow.iter().all(|f| f.name != "main.rs"));
    }
}
