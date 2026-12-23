//! Project layer: find Git repositories and describe them.

use std::fs;
use std::path::{Path, PathBuf};

use daemonone_core::config::ScanConfig;
use daemonone_core::model::ProjectMeta;
use daemonone_core::time::now;

/// Walk `roots` (depth-limited) and describe every directory containing `.git`.
pub fn collect_projects(roots: &[PathBuf], cfg: &ScanConfig) -> Vec<ProjectMeta> {
    let mut out = Vec::new();
    for root in roots {
        walk(root, 0, cfg, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

fn is_ignored(name: &str, cfg: &ScanConfig) -> bool {
    name.starts_with('.') || cfg.ignore.iter().any(|i| i == name)
}

fn walk(dir: &Path, depth: usize, cfg: &ScanConfig, out: &mut Vec<ProjectMeta>) {
    if dir.join(".git").exists() {
        out.push(describe_project(dir));
        return; // do not descend into repositories
    }
    if depth >= cfg.max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if is_ignored(&name, cfg) {
            continue;
        }
        walk(&entry.path(), depth + 1, cfg, out);
    }
}

/// Resolve the real git directory (`.git` may be a file in worktrees/submodules).
fn git_dir(repo: &Path) -> Option<PathBuf> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let rel = text.trim().strip_prefix("gitdir:")?.trim();
    let p = Path::new(rel);
    Some(if p.is_absolute() { p.to_path_buf() } else { repo.join(p) })
}

/// Current branch name, or `detached@<short-hash>`.
pub fn read_branch(repo: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir(repo)?.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(b) = head.strip_prefix("ref: refs/heads/") {
        Some(b.to_string())
    } else if head.is_empty() {
        None
    } else {
        Some(format!("detached@{}", &head[..head.len().min(7)]))
    }
}

/// URL of the `origin` remote, parsed from `.git/config`.
pub fn read_origin_url(repo: &Path) -> Option<String> {
    let cfg = fs::read_to_string(git_dir(repo)?.join("config")).ok()?;
    let mut in_origin = false;
    for line in cfg.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_origin = l.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim() == "url" {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Describe the repo: name, branch, remote, workspace kind, build targets.
pub fn describe_project(dir: &Path) -> ProjectMeta {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| dir.display().to_string());
    let (workspace, build_targets) = detect_build(dir);
    ProjectMeta {
        name,
        path: dir.display().to_string(),
        branch: read_branch(dir),
        remote_url: read_origin_url(dir),
        workspace,
        build_targets,
        updated_at: now(),
    }
}

fn detect_build(dir: &Path) -> (Option<String>, Vec<String>) {
    let mut kinds: Vec<String> = vec![];
    let mut targets: Vec<String> = vec![];

    if let Ok(text) = fs::read_to_string(dir.join("Cargo.toml")) {
        match text.parse::<toml::Value>() {
            Ok(v) => {
                if let Some(ws) = v.get("workspace") {
                    let n = ws.get("members").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0);
                    kinds.push(format!("cargo workspace ({n} members)"));
                } else {
                    kinds.push("cargo package".to_string());
                }
            }
            Err(_) => kinds.push("cargo".to_string()),
        }
        targets.push("cargo build".into());
        targets.push("cargo test".into());
    }
    if let Ok(text) = fs::read_to_string(dir.join("package.json")) {
        kinds.push("node".to_string());
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(scripts) = v.get("scripts").and_then(|s| s.as_object()) {
                for k in scripts.keys().take(8) {
                    targets.push(format!("npm run {k}"));
                }
            }
        }
    }
    if dir.join("go.mod").exists() {
        kinds.push("go module".to_string());
        targets.push("go build ./...".into());
        targets.push("go test ./...".into());
    }
    if dir.join("pyproject.toml").exists() || dir.join("setup.py").exists() {
        kinds.push("python".to_string());
    }
    if let Ok(text) = fs::read_to_string(dir.join("Makefile")) {
        kinds.push("make".to_string());
        for line in text.lines() {
            if let Some((t, _)) = line.split_once(':') {
                let ok = !t.is_empty()
                    && !t.starts_with('.')
                    && !t.starts_with('\t')
                    && !t.contains('=')
                    && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                if ok && targets.len() < 20 {
                    targets.push(format!("make {t}"));
                }
            }
        }
    }
    for f in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"] {
        if dir.join(f).exists() {
            kinds.push("docker compose".to_string());
            targets.push("docker compose up".into());
            break;
        }
    }
    targets.dedup();
    let workspace = if kinds.is_empty() { None } else { Some(kinds.join(", ")) };
    (workspace, targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_repo(root: &Path, name: &str, branch: &str) -> PathBuf {
        let repo = root.join(name);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
        fs::write(
            repo.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@example.com:me/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
        )
        .unwrap();
        repo
    }

    #[test]
    fn finds_repos_branch_remote_and_build_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = fake_repo(tmp.path(), "demo", "feature-x");
        fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n").unwrap();
        fs::write(repo.join("docker-compose.yml"), "services: {}\n").unwrap();
        fake_repo(&tmp.path().join("nested/deeper"), "other", "main");
        fs::create_dir_all(tmp.path().join("not-a-repo")).unwrap();

        let found = collect_projects(&[tmp.path().to_path_buf()], &ScanConfig::default());
        assert_eq!(found.len(), 2);
        let demo = found.iter().find(|p| p.name == "demo").unwrap();
        assert_eq!(demo.branch.as_deref(), Some("feature-x"));
        assert_eq!(demo.remote_url.as_deref(), Some("git@example.com:me/x.git"));
        assert!(demo.workspace.as_deref().unwrap().contains("cargo package"));
        assert!(demo.build_targets.contains(&"cargo build".to_string()));
        assert!(demo.build_targets.contains(&"docker compose up".to_string()));
    }

    #[test]
    fn detached_head_and_depth_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = fake_repo(tmp.path(), "d", "x");
        fs::write(repo.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(read_branch(&repo).as_deref(), Some("detached@0123456"));

        let deep = tmp.path().join("a/b/c/d/e");
        fake_repo(&deep, "toodeep", "main");
        let cfg = ScanConfig { max_depth: 2, ..ScanConfig::default() };
        let found = collect_projects(&[tmp.path().to_path_buf()], &cfg);
        assert!(found.iter().all(|p| p.name != "toodeep"));
    }

    #[test]
    fn ignored_directories_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        fake_repo(&tmp.path().join("node_modules"), "dep", "main");
        assert!(collect_projects(&[tmp.path().to_path_buf()], &ScanConfig::default()).is_empty());
    }

    #[test]
    fn gitdir_file_worktree_is_supported() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real-git");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", real.display())).unwrap();
        assert_eq!(read_branch(&wt).as_deref(), Some("wt"));
    }
}
