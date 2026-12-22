use std::io::{self, IsTerminal};
use std::process::Command;

use semver::Version;

use channel::Channel;
use update_notes::{NOTE_LINES, first_lines};

mod artifacts;
mod candidate;
#[path = "../../src/updater/channel.rs"]
#[allow(dead_code)] // The settings names are only used by the app.
mod channel;
mod checks;
mod github;
mod notes;
mod pr;
mod tui;
#[path = "../../src/updater/notes.rs"]
mod update_notes;
mod versions;

const HELP: &str = "cargo x release [VERSION] [OPTIONS]

With no version, choose a release and review its Markdown notes interactively.
A release is a pull request from release/vX.Y.Z into master. Merging it publishes.
Use patch, minor, major, beta, rc, stable or an explicit version like 0.2.0-beta.1.
Patch, minor and major start from Stable. Beta and RC advance independently.
Stable promotes the latest active RC, or the latest beta when no RC is active.
In the TUI use Tab to switch pages. Explicit versions skip confirmation.

  act                Run the local Windows release checks with act
  history            Browse recent GitHub releases and unfinished drafts
  verify TAG         Download and verify published assets
  retry TAG          Confirm a failed GitHub Actions rerun
  resume TAG         Recheck, push a local release branch and open its pull request
  candidate VERSION [--serve]
                     Build a candidate into dist/candidates and optionally serve it to the updater

  --dry-run          Preview without checks or pushing
  --test             With --dry-run, run local checks and act without pushing
  --watch            Follow the pull request and publication, then verify the assets
  --watch-tag TAG    Follow an existing release without pushing
  --no-push          Create only a local release branch
  --remote NAME      Remote for the release branch (default origin)
  --notes FILE       Read Markdown instead of generating notes from Git
  --skip-checks      Skip formatting and Clippy
  --non-interactive  Require VERSION and skip prompts
  -h, --help         Show this help";

#[derive(Default)]
struct Options {
    version: Option<String>,
    remote: String,
    notes: Option<String>,
    dry: bool,
    test: bool,
    local: bool,
    skip: bool,
    scripted: bool,
    watch: bool,
    watch_tag: Option<String>,
}

impl Options {
    fn checks_label(&self) -> &'static str {
        match (self.dry, self.test, self.skip) {
            (true, false, _) => "Preview only",
            (true, true, true) => "act workspace & package tests",
            (true, true, false) => "Formatting, Clippy and act workspace & package tests",
            (false, _, true) => "Skipped",
            (false, _, false) => "Formatting and Clippy",
        }
    }
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut opts = Options { remote: "origin".into(), ..Default::default() };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => opts.dry = true,
            "--test" => opts.test = true,
            "--watch" => opts.watch = true,
            "--no-push" => opts.local = true,
            "--skip-checks" => opts.skip = true,
            "--non-interactive" => opts.scripted = true,
            "--remote" | "--notes" | "--watch-tag" => {
                let value = args
                    .next()
                    .filter(|v| !v.starts_with('-') && !v.is_empty())
                    .ok_or_else(|| format!("{arg} needs a value"))?;
                if arg == "--remote" {
                    opts.remote.clone_from(value);
                } else if arg == "--watch-tag" {
                    opts.watch_tag = Some(value.clone());
                } else {
                    opts.notes = Some(value.clone());
                }
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ if opts.version.is_some() => return Err(format!("unexpected argument {arg}")),
            _ => opts.version = Some(arg.clone()),
        }
    }
    if opts.test && !opts.dry {
        return Err("--test requires --dry-run".into());
    }
    if opts.watch && opts.local {
        return Err("--watch requires a push".into());
    }
    if opts.watch_tag.is_some()
        && (opts.version.is_some()
            || opts.watch
            || opts.local
            || opts.dry
            || opts.notes.is_some()
            || opts.skip)
    {
        return Err("use --watch-tag TAG by itself or with --remote NAME".into());
    }
    Ok(opts)
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(crate::root())
        .args(args)
        .output()
        .map_err(|e| format!("cannot start git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn check_head(branch: &str, head: &str) -> Result<(), String> {
    if branch.is_empty() {
        return Err("check out a branch before releasing".into());
    }
    if git(&["branch", "--show-current"])? != branch || git(&["rev-parse", "HEAD"])? != head {
        return Err("branch or commit changed; run release again".into());
    }
    if !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return Err("commit or stash tracked changes before releasing".into());
    }
    Ok(())
}

struct Repo {
    branch: String,
    head: String,
    dirty: bool,
    merged: Vec<Version>,
    local: Vec<Version>,
    remote: Vec<Version>,
    master: Option<String>,
    sync: String,
    github: Option<String>,
    workflow: String,
    can_watch: bool,
}

fn sync_status(remote: &str, branch: &str, head: &str, refs: &str) -> String {
    let sha = |name: &str| {
        refs.lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, r)| *r == format!("refs/heads/{name}"))
            .map(|(sha, _)| sha)
    };
    let (label, other) = if let Some(other) = sha(branch) {
        (format!("{remote}/{branch}"), other)
    } else if let Some(master) = sha("master") {
        (format!("New branch vs {remote}/master"), master)
    } else {
        return format!("New branch on {remote}");
    };
    if other == head {
        return format!("{label}, in sync");
    }
    if let Ok(counts) = git(&["rev-list", "--left-right", "--count", &format!("{head}...{other}")])
        && let Some((ahead, behind)) = counts.split_once('\t')
    {
        return format!("{label}, {ahead} ahead, {behind} behind");
    }
    format!("{label}, fetch remote changes")
}

impl Repo {
    fn read(opts: &Options) -> Result<Self, String> {
        if !opts.local {
            let _ = git(&["fetch", "--quiet", "--tags", &opts.remote]);
        }
        let branch = git(&["branch", "--show-current"])?;
        let head = git(&["rev-parse", "HEAD"])?;
        let tags = |list: String| {
            list.lines().filter_map(|s| versions::parse(s.strip_prefix('v')?)).collect()
        };
        let mut repo = Self {
            merged: tags(git(&["tag", "--merged", &head, "--list", "v*"])?),
            local: tags(git(&["tag", "--list", "v*"])?),
            dirty: !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty(),
            head,
            branch,
            remote: vec![],
            master: None,
            sync: "Local only".into(),
            github: None,
            workflow: "Remote checks skipped".into(),
            can_watch: false,
        };
        if !opts.local {
            let url = git(&["remote", "get-url", "--push", &opts.remote])?;
            let refs = git(&[
                "ls-remote",
                "--refs",
                "--",
                &url,
                "refs/heads/master",
                &format!("refs/heads/{}", repo.branch),
                "refs/tags/v*",
            ])?;
            repo.master = refs
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .find(|(_, r)| *r == "refs/heads/master")
                .map(|(sha, _)| sha.to_owned());
            repo.sync = sync_status(&opts.remote, &repo.branch, &repo.head, &refs);
            repo.remote = refs
                .lines()
                .filter_map(|s| versions::parse(s.split_once("refs/tags/v")?.1))
                .collect();
            repo.github = github::repository(&url).map(str::to_owned);
            repo.workflow = match &repo.github {
                Some(slug) => match github::readiness(slug) {
                    Ok(status) => {
                        repo.can_watch = true;
                        status
                    }
                    Err(_) => "Workflow unknown, check gh auth status".into(),
                },
                None => "No GitHub workflow on this remote".into(),
            };
        }
        Ok(repo)
    }
    fn tags(&self, local: bool) -> Vec<Version> {
        let mut tags = self.local.clone();
        if !local {
            tags.extend_from_slice(&self.remote);
        }
        tags
    }
    fn status(&self) -> String {
        format!(
            "{}, {}, {}",
            if self.branch.is_empty() { "Detached HEAD" } else { &self.branch },
            &self.head[..10],
            if self.dirty { "tracked changes" } else { "clean tracked tree" }
        )
    }
}

struct ChannelChange {
    channel: &'static str,
    before: String,
    after: String,
    result: &'static str,
}

fn simulation(repo: &Repo, v: &Version, local: bool) -> Vec<ChannelChange> {
    let published = if local { &repo.local } else { &repo.remote };
    let mut lines = vec![];
    for channel in Channel::ALL {
        let prev = published.iter().filter(|p| channel.takes(&p.to_string())).max();
        let eligible = channel.takes(&v.to_string());
        let newer = eligible && prev.is_none_or(|p| v > p);
        let before = prev.map_or_else(|| "none".into(), ToString::to_string);
        let after = if newer { v.to_string() } else { before.clone() };
        let result = if newer {
            "update"
        } else if eligible {
            "superseded"
        } else {
            "unchanged"
        };
        lines.push(ChannelChange { channel: versions::label(channel), before, after, result });
    }
    lines
}

fn display_plan(repo: &Repo, opts: &Options, target: &Version, body: &str) {
    println!("OpenWave: {}\n{}\n{}", repo.status(), repo.sync, repo.workflow);
    for c in Channel::ALL {
        let last = |tags: &[Version]| {
            versions::latest(tags, c).map_or_else(|| "none".into(), |v| format!("v{v}"))
        };
        println!(
            "{}: local {}, remote {}",
            versions::label(c),
            last(&repo.local),
            last(&repo.remote)
        );
    }
    println!("\n{body}\n\nUpdate card for OpenWave {target}");
    for line in first_lines(body, NOTE_LINES) {
        println!("  • {line}");
    }
    println!("\nUpdate channels");
    for change in simulation(repo, target, opts.local) {
        println!("{:<18} {} → {}   {}", change.channel, change.before, change.after, change.result);
    }
    println!("\nChecks: {}", opts.checks_label());
    if opts.dry {
        println!("Dry run, no branch or pull request");
        if !opts.local {
            println!("Preview destination: {} → {}", repo.branch, opts.remote);
        }
        return;
    }
    println!("Branch release/v{target} from {} at {}", repo.branch, &repo.head[..10]);
    if !opts.local {
        println!(
            "Pull request into master on {}{}",
            opts.remote,
            if opts.watch { " and monitor GitHub Actions" } else { "" }
        );
    }
}

fn version(tag: &str) -> Result<Version, String> {
    versions::parse(tag.strip_prefix('v').unwrap_or(tag))
        .ok_or_else(|| format!("invalid release version: {tag}"))
}

fn subcommand(args: &[String]) -> Result<(), String> {
    match args {
        [cmd] if cmd == "act" => checks::run(&git(&["rev-parse", "HEAD"])?, false, true, false),
        [cmd] if cmd == "history" => {
            let pages = github::history(&github::origin()?)?;
            println!("{}", pages.join("\n\n─────────────────\n\n"));
            Ok(())
        }
        [cmd, name] if cmd == "verify" || cmd == "retry" => {
            let tag = format!("v{}", version(name)?);
            let repo = github::origin()?;
            if cmd == "verify" {
                artifacts::verify(&repo, &tag)
            } else {
                github::retry(&repo, &tag)
            }
        }
        [cmd, rest @ ..] if cmd == "candidate" => candidate::run(rest),
        _ => Err(HELP.into()),
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| matches!(a.as_str(), "help" | "-h" | "--help")) {
        println!("{HELP}");
        return Ok(());
    }
    if matches!(
        args.first().map(String::as_str),
        Some("act" | "history" | "verify" | "retry" | "candidate")
    ) {
        return subcommand(args);
    }
    let resume = args.first().is_some_and(|s| s == "resume");
    let mut opts = options(if resume { &args[1..] } else { args })?;
    if resume
        && (opts.version.is_none()
            || opts.local
            || opts.notes.is_some()
            || opts.watch_tag.is_some())
    {
        return Err("resume requires a local release branch and a push destination".into());
    }
    if let Some(tag) = &opts.watch_tag {
        tag.strip_prefix('v')
            .and_then(versions::parse)
            .ok_or("expected an existing tag such as v0.1.0")?;
        let url = git(&["remote", "get-url", "--push", &opts.remote])?;
        let slug = github::repository(&url).ok_or("monitoring requires a github.com remote")?;
        return github::watch(slug, tag, false);
    }
    if opts.version.is_none()
        && (opts.scripted || !io::stdin().is_terminal() || !io::stdout().is_terminal())
    {
        return Err("specify a version, e.g. cargo x release beta --dry-run".into());
    }
    let repo = Repo::read(&opts)?;
    let mut notes = notes::Notes::default();
    if let Some(path) = &opts.notes {
        notes.file = Some(std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?);
    }
    let (target, body) = if let Some(choice) = &opts.version {
        let (v, body) = if resume {
            let v = version(choice)?;
            versions::next(&repo.remote, &v.to_string())?;
            let body = pr::load_notes(&format!("v{v}"))?;
            (v, body)
        } else {
            let v = versions::next(&repo.tags(opts.local), choice)?;
            let body = notes.generate(&repo.merged, &v, &repo.head)?;
            (v, body)
        };
        (v, body)
    } else {
        let Some(plan) = tui::run(&repo, &mut opts, &mut notes)? else {
            println!("Release cancelled.");
            return Ok(());
        };
        plan
    };
    if body.trim().is_empty() {
        return Err("release notes are empty".into());
    }
    display_plan(&repo, &opts, &target, &body);
    if opts.dry {
        if opts.test {
            checks::run(&repo.head, !opts.skip, true, opts.version.is_none())?;
            println!("Local checks passed.");
        }
        println!("Dry run complete. Nothing was created or pushed.");
        return Ok(());
    }
    if opts.watch && !repo.can_watch {
        return Err(
            "monitoring requires a GitHub remote and authenticated gh with Actions access".into()
        );
    }
    let tag = format!("v{target}");
    let Repo { branch, head, master, github, .. } = repo;
    check_head(&branch, &head)?;
    let slug = if opts.local {
        None
    } else {
        let slug = github.ok_or("a release pull request needs a github.com remote")?;
        pr::ensure_none_open(&slug)?;
        if let Some(master) = &master {
            pr::confirm_base(&opts.remote, &head, master, opts.scripted)?;
        }
        Some(slug)
    };
    if resume {
        pr::resumable(&tag, &head)?;
    } else {
        pr::ensure_free((!opts.local).then_some(opts.remote.as_str()), &tag)?;
    }
    checks::run(&head, !opts.skip, false, opts.version.is_none())?;
    check_head(&branch, &head)?;
    if !resume {
        pr::save_notes(&tag, &body)?;
        pr::create_branch(&tag, &head)?;
    }
    let release_branch = pr::branch(&tag);
    let Some(slug) = slug else {
        println!("Created {release_branch} locally.");
        return Ok(());
    };
    let url = pr::open(&slug, &opts.remote, &tag, &body).map_err(|e| {
        format!(
            "{e}\n{release_branch} remains. Retry with cargo x release resume {tag} --remote {}",
            opts.remote
        )
    })?;
    println!("Opened {url}\nMerging it publishes {tag}.");
    if opts.watch {
        github::watch(&slug, &tag, true)
            .map_err(|e| format!("{tag} is open for review. Monitoring stopped: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dry_runs_only_test_on_request() {
        let args = ["beta".into(), "--dry-run".into(), "--test".into(), "--skip-checks".into()];
        assert!(!options(&args[..2]).unwrap().test);
        let opts = options(&args).unwrap();
        assert!(opts.test && opts.dry);
        assert_eq!(opts.checks_label(), "act workspace & package tests");
    }

    #[test]
    fn refuses_ambiguous_arguments() {
        for args in [
            vec!["beta", "rc"],
            vec!["beta", "--test"],
            vec!["--remote", "--dry-run"],
            vec!["--notes"],
            vec!["--no-puhs"],
            vec!["--watch", "--no-push"],
            vec!["--watch-tag", "v0.1.0", "beta"],
        ] {
            assert!(options(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err());
        }
    }
}
