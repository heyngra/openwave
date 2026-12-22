use super::git;
use serde_json::Value;
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

pub(super) fn branch(tag: &str) -> String {
    format!("release/{tag}")
}

fn subject(tag: &str) -> String {
    format!("chore: release {tag}")
}

fn notes_path(tag: &str) -> PathBuf {
    crate::root().join(".local/release").join(format!("{tag}.md"))
}

pub(super) fn save_notes(tag: &str, body: &str) -> Result<(), String> {
    let path = notes_path(tag);
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    fs::create_dir_all(path.parent().unwrap())
        .and_then(|()| fs::write(&path, format!("{}\n", body.trim())))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(super) fn load_notes(tag: &str) -> Result<String, String> {
    let path = notes_path(tag);
    fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

fn gh(args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut child = Command::new("gh")
        .current_dir(crate::root())
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("GitHub CLI unavailable: {e}"))?;
    let written = child.stdin.take().unwrap().write_all(input.unwrap_or_default().as_bytes());
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    written.map_err(|e| format!("cannot write to gh: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn list(repo: &str, filters: &[&str], fields: &str) -> Result<Vec<Value>, String> {
    let mut args = vec!["pr", "list", "--repo", repo, "--base", "master", "--json", fields];
    args.extend_from_slice(filters);
    serde_json::from_str(&gh(&args, None)?).map_err(|e| e.to_string())
}

pub(super) fn find(repo: &str, tag: &str) -> Result<Option<Value>, String> {
    let list = list(
        repo,
        &["--head", &branch(tag), "--state", "all"],
        "number,state,url,headRefOid,isCrossRepository",
    )?;
    Ok(list.into_iter().find(|pr| pr["isCrossRepository"] != true))
}

fn open_release(list: &[Value]) -> Option<&str> {
    list.iter()
        .find(|pr| {
            pr["isCrossRepository"] != true
                && pr["headRefName"].as_str().is_some_and(|name| name.starts_with("release/v"))
        })
        .and_then(|pr| pr["url"].as_str())
}

pub(super) fn ensure_none_open(repo: &str) -> Result<(), String> {
    let list =
        list(repo, &["--state", "open", "--limit", "100"], "url,headRefName,isCrossRepository")?;
    match open_release(&list) {
        Some(url) => {
            Err(format!("a release pull request is already open: {url}\nMerge or close it first"))
        }
        None => Ok(()),
    }
}

pub(super) fn confirm_base(
    remote: &str,
    head: &str,
    master: &str,
    scripted: bool,
) -> Result<(), String> {
    if head == master {
        return Ok(());
    }
    let short = |sha: &str| sha.chars().take(10).collect::<String>();
    let difference = format!("HEAD {} differs from {remote}/master {}", short(head), short(master));
    if scripted || !io::stdin().is_terminal() {
        return Err(format!(
            "{difference}. Check out {remote}/master, or run interactively to confirm"
        ));
    }
    println!("{difference}. Release from HEAD anyway? [y/N]");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return Err("release cancelled".into());
    }
    Ok(())
}

pub(super) fn ensure_free(remote: Option<&str>, tag: &str) -> Result<(), String> {
    let branch = branch(tag);
    if git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok() {
        return Err(format!(
            "{branch} already exists. Use cargo x release resume {tag}, or delete it with git branch -D {branch}"
        ));
    }
    if let Some(remote) = remote
        && !git(&["ls-remote", "--heads", remote, &branch])?.is_empty()
    {
        return Err(format!(
            "{remote}/{branch} is left from an earlier attempt. Delete it with git push {remote} --delete {branch}"
        ));
    }
    Ok(())
}

/// The release commit only sets the version. It is built in a private index, so
/// the working tree and the checked-out branch stay as they are.
pub(super) fn create_branch(tag: &str, head: &str) -> Result<(), String> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let index = dir.path().join("index");
    let scratch = dir.path().join("file");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(crate::root())
            .env("GIT_INDEX_FILE", &index)
            .args(args)
            .output()
            .map_err(|e| format!("cannot start git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    run(&["read-tree", head])?;
    for (path, bump) in
        [("Cargo.toml", manifest_version as fn(&str, &str) -> _), ("Cargo.lock", lock_version)]
    {
        let text = run(&["cat-file", "blob", &format!("{head}:{path}")])?;
        fs::write(&scratch, bump(&text, version)?).map_err(|e| e.to_string())?;
        let scratch = scratch.to_string_lossy();
        let blob = run(&["hash-object", "-w", "--no-filters", &scratch])?;
        run(&["update-index", "--cacheinfo", &format!("100644,{},{path}", blob.trim())])?;
    }
    let tree = run(&["write-tree"])?;
    let commit = git(&["commit-tree", tree.trim(), "-p", head, "-m", &subject(tag)])?;
    git(&["branch", "--no-track", &branch(tag), &commit])?;
    Ok(())
}

/// Replaces the first `version = ` line after the line `header`.
fn set_version(text: &str, header: &str, version: &str) -> Result<String, String> {
    let mut inside = false;
    let mut done = false;
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.split_inclusive('\n') {
        if !done && inside && line.starts_with("version = ") {
            let ending = &line[line.trim_end_matches(['\r', '\n']).len()..];
            out.push_str(&format!("version = \"{version}\"{ending}"));
            done = true;
            continue;
        }
        if line.trim_end() == header {
            inside = true;
        }
        out.push_str(line);
    }
    done.then_some(out).ok_or_else(|| format!("no version found after {header}"))
}

pub(super) fn manifest_version(text: &str, version: &str) -> Result<String, String> {
    set_version(text, "[package]", version)
}

pub(super) fn lock_version(text: &str, version: &str) -> Result<String, String> {
    set_version(text, "name = \"openwave\"", version)
}

pub(super) fn resumable(tag: &str, head: &str) -> Result<(), String> {
    let branch = branch(tag);
    let reference = format!("refs/heads/{branch}");
    if git(&["rev-parse", "--verify", &format!("{reference}^")])? != head
        || git(&["log", "-1", "--format=%s", &reference])? != subject(tag)
    {
        return Err(format!("resume requires {branch} to be cut from HEAD"));
    }
    Ok(())
}

pub(super) fn open(repo: &str, remote: &str, tag: &str, body: &str) -> Result<String, String> {
    let branch = branch(tag);
    git(&["push", "--set-upstream", remote, &branch])?;
    gh(
        &[
            "pr",
            "create",
            "--repo",
            repo,
            "--base",
            "master",
            "--head",
            &branch,
            "--title",
            &format!("OpenWave {tag}"),
            "--body-file",
            "-",
        ],
        Some(body),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bumps_only_the_openwave_version() {
        let manifest =
            "[package]\r\nname = \"openwave\"\r\nversion = \"0.1.0\"\r\n\r\n[dependencies]\r\n";
        assert_eq!(
            manifest_version(manifest, "0.2.0-rc.1").unwrap(),
            manifest.replace("0.1.0", "0.2.0-rc.1")
        );
        let lock =
            "name = \"a\"\nversion = \"0.1.0\"\n\nname = \"openwave\"\nversion = \"0.1.0\"\n";
        assert_eq!(
            lock_version(lock, "0.2.0").unwrap(),
            "name = \"a\"\nversion = \"0.1.0\"\n\nname = \"openwave\"\nversion = \"0.2.0\"\n"
        );
        assert!(lock_version("name = \"a\"\n", "1.0.0").is_err());
    }

    #[test]
    fn only_our_own_release_branches_count_as_open() {
        let list = [
            json!({"url":"a","headRefName":"feat/x","isCrossRepository":false}),
            json!({"url":"b","headRefName":"release/v1.0.0","isCrossRepository":true}),
        ];
        assert_eq!(open_release(&list), None);
        let ours = [json!({"url":"c","headRefName":"release/v1.0.0","isCrossRepository":false})];
        assert_eq!(open_release(&ours), Some("c"));
    }
}
