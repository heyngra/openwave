use serde_json::Value;
use std::{process::Command, time::Duration};

pub(super) fn repository(url: &str) -> Option<&str> {
    let repo = ["https://github.com/", "git@github.com:", "ssh://git@github.com/"]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))?
        .trim_end_matches('/');
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let (owner, name) = repo.split_once('/')?;
    [owner, name]
        .iter()
        .all(|part| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .then_some(repo)
}

pub(super) fn api(repo: &str, path: &str) -> Result<Value, String> {
    let output = Command::new("gh")
        .args(["api", "--hostname", "github.com", &format!("repos/{repo}/{path}")])
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .map_err(|e| format!("GitHub CLI unavailable: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

pub(super) fn readiness(repo: &str) -> Result<String, String> {
    let workflow = api(repo, "actions/workflows/release.yml")?;
    let state = workflow["state"].as_str().unwrap_or("unknown");
    Ok(format!("Workflow {state}"))
}

fn titled<'a>(runs: &'a Value, title: &str) -> Option<&'a Value> {
    runs["workflow_runs"].as_array()?.iter().find(|r| r["display_title"] == title)
}

fn publish_title(tag: &str) -> String {
    format!("Publish release/{tag}")
}

fn publish_run(repo: &str, tag: &str) -> Result<Option<Value>, String> {
    let runs =
        api(repo, "actions/workflows/publish.yml/runs?event=pull_request_target&per_page=100")?;
    Ok(titled(&runs, &publish_title(tag)).cloned())
}

fn build_run(repo: &str, head: &str) -> Result<Option<Value>, String> {
    let runs = api(
        repo,
        &format!(
            "actions/workflows/release.yml/runs?event=pull_request&head_sha={head}&per_page=1"
        ),
    )?;
    Ok(runs["workflow_runs"].as_array().and_then(|runs| runs.first()).cloned())
}

pub(super) fn published(repo: &str, tag: &str) -> Result<String, String> {
    let release = api(repo, &format!("releases/tags/{tag}"))?;
    if release["draft"] != false {
        return Err("the release is still a draft".into());
    }
    Ok(release["html_url"].as_str().unwrap_or(tag).to_owned())
}

fn progress(run: &Value, jobs: &Value) -> String {
    let mut lines = vec![format!("Release  {}", run["status"].as_str().unwrap_or("?"))];
    for job in jobs["jobs"].as_array().into_iter().flatten() {
        let status =
            job["conclusion"].as_str().or_else(|| job["status"].as_str()).unwrap_or("unknown");
        let step = job["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["status"] == "in_progress")
            .and_then(|s| s["name"].as_str())
            .unwrap_or("");
        lines.push(format!("  {status:12} {}  {step}", job["name"].as_str().unwrap_or("?")));
    }
    lines.join("\n")
}

pub(super) fn origin() -> Result<String, String> {
    let url = super::git(&["remote", "get-url", "--push", "origin"])?;
    repository(&url).map(str::to_owned).ok_or("origin is not a github.com repository".into())
}

pub(super) fn history(repo: &str) -> Result<Vec<String>, String> {
    let releases = api(repo, "releases?per_page=30")?;
    let runs =
        api(repo, "actions/workflows/publish.yml/runs?event=pull_request_target&per_page=100")
            .unwrap_or_default();
    let mut pages = vec![];
    for release in releases.as_array().ok_or("invalid release history")? {
        let Some(tag) = release["tag_name"].as_str() else {
            continue;
        };
        let Ok(v) = super::version(tag) else { continue };
        let status = titled(&runs, &publish_title(tag))
            .and_then(|r| r["conclusion"].as_str().or_else(|| r["status"].as_str()))
            .unwrap_or("unknown");
        let files = super::artifacts::assets(release)?;
        let size = |name: &str| {
            files
                .iter()
                .find(|a| a["name"] == name)
                .and_then(|a| a["size"].as_u64())
                .map_or_else(|| "missing".into(), super::artifacts::size)
        };
        let kind = if release["draft"] == true {
            "DRAFT"
        } else if release["prerelease"] == true {
            "Preview"
        } else {
            "Stable"
        };
        pages.push(format!(
            "{tag}   {kind}   Workflow {status}\nMSI {}   Portable {}\n{}\n\n{}",
            size(&format!("OpenWave-{v}-win-x64.msi")),
            size(&format!("OpenWave-{v}-win-x64-portable.zip")),
            release["html_url"].as_str().unwrap_or(""),
            release["body"].as_str().unwrap_or("")
        ));
    }
    if pages.is_empty() {
        return Err("no releases found".into());
    }
    Ok(pages)
}

fn release_pr(repo: &str, tag: &str) -> Result<Value, String> {
    super::pr::find(repo, tag)?.ok_or_else(|| format!("no release pull request for {tag}"))
}

pub(super) fn retry(repo: &str, tag: &str) -> Result<(), String> {
    let pr = release_pr(repo, tag)?;
    let run = if pr["state"] == "MERGED" {
        publish_run(repo, tag)?
    } else {
        build_run(repo, pr["headRefOid"].as_str().ok_or("missing head commit")?)?
    }
    .ok_or("no matching release run")?;
    if run["conclusion"] != "failure" {
        return Err("only a failed run can be retried".into());
    }
    let id = run["id"].as_u64().ok_or("missing run ID")?;
    if published(repo, tag).is_ok() {
        return Err("this release has already been published".into());
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return Err("retry requires interactive confirmation".into());
    }
    println!(
        "Retry failed jobs for {repo} {tag}, run {id}. This can publish the release. Type {tag} to confirm."
    );
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    if answer.trim() != tag {
        return Err("retry cancelled".into());
    }
    crate::run(std::process::Command::new("gh").args([
        "run",
        "rerun",
        &id.to_string(),
        "--failed",
        "--repo",
        repo,
    ]))?;
    println!("Resume with cargo x release --watch-tag {tag}");
    Ok(())
}

pub(super) fn watch(repo: &str, tag: &str, verify: bool) -> Result<(), String> {
    let mut last = String::new();
    println!("Following {repo} {tag}. Ctrl+C stops monitoring only.");
    loop {
        let pr = release_pr(repo, tag)?;
        let url = pr["url"].as_str().unwrap_or(tag);
        let merged = pr["state"] == "MERGED";
        let run = match pr["state"].as_str() {
            Some("MERGED") => publish_run(repo, tag)?,
            Some("OPEN") => {
                build_run(repo, pr["headRefOid"].as_str().ok_or("missing head commit")?)?
            }
            _ => return Err(format!("{url} was closed without merging")),
        };
        let mut report = if merged { format!("Merged {url}") } else { format!("Open {url}") };
        if let Some(run) = &run {
            let number = run["id"].as_u64().ok_or("missing workflow run ID")?;
            let jobs = api(repo, &format!("actions/runs/{number}/jobs?per_page=100"))?;
            report = format!("{report}\n{}", progress(run, &jobs));
            if !merged && run["conclusion"] == "success" {
                report.push_str("\nReady. Merge the pull request to publish.");
            }
        }
        if last != report {
            println!("{report}");
            last = report;
        }
        if merged
            && let Some(run) = run
            && run["status"] == "completed"
        {
            if run["conclusion"] != "success" {
                return Err(format!(
                    "publishing finished with {}. Retry failed jobs with cargo x release retry {tag}",
                    run["conclusion"]
                ));
            }
            println!("Published {}", published(repo, tag)?);
            return if verify { super::artifacts::verify(repo, tag) } else { Ok(()) };
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn follows_only_the_matching_publish_run() {
        let runs = json!({"workflow_runs":[
            {"display_title":"Discard release/v1.0.0"},
            {"display_title":"Publish release/v1.0.0-rc.1"},
            {"id":5,"display_title":"Publish release/v1.0.0","status":"waiting"}
        ]});
        let run = titled(&runs, &publish_title("v1.0.0")).unwrap();
        assert_eq!(run["id"], 5);
        let jobs = json!({"jobs":[{"name":"release","status":"in_progress","steps":[{"name":"Build","status":"in_progress"}]}]});
        let status = progress(run, &jobs);
        assert!(status.contains("release") && status.contains("Build"));
        assert_eq!(repository("git@github.com:heyngra/openwave.git"), Some("heyngra/openwave"));
        assert_eq!(repository("https://elsewhere.com/a/b"), None);
    }
}
