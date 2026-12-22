use super::github;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, process::Command};

pub(super) fn sha(path: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    use io::Read;
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn download(repo: &str, tag: &str, dir: &Path, names: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new("gh");
    cmd.args(["release", "download", tag, "--repo", repo, "--dir"]).arg(dir);
    for name in names {
        cmd.args(["--pattern", name]);
    }
    crate::run(&mut cmd)
}

pub(super) fn assets(release: &Value) -> Result<&[Value], String> {
    release["assets"].as_array().map(Vec::as_slice).ok_or("missing release assets".into())
}
fn asset<'a>(release: &'a Value, name: &str) -> Result<&'a Value, String> {
    assets(release)?
        .iter()
        .find(|a| a["name"] == name && a["size"].as_u64().unwrap_or_default() > 0)
        .ok_or_else(|| format!("missing or empty {name}"))
}

/// The files of a release, in the order SHA256SUMS.txt lists them.
pub(super) fn files(version: &str) -> [String; 3] {
    [
        format!("OpenWave-{version}-win-x64.msi"),
        format!("OpenWave-{version}-win-x64-portable.zip"),
        "OpenWave.streamDeckPlugin".into(),
    ]
}

pub(super) const SUMS: &str = "SHA256SUMS.txt";

pub(super) fn verify(repo: &str, tag: &str) -> Result<(), String> {
    let release = github::api(repo, &format!("releases/tags/{tag}"))?;
    if release["draft"] != false || release["prerelease"] != tag.contains('-') {
        return Err("unexpected release channel or unpublished draft".into());
    }
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let dir = dir.path();
    let listed = files(&tag[1..]);
    let mut names = listed.iter().map(String::as_str).collect::<Vec<_>>();
    names.push(SUMS);
    for name in &names {
        asset(&release, name)?;
    }
    download(repo, tag, dir, &names)?;
    let text = fs::read_to_string(dir.join(SUMS)).map_err(|e| format!("{SUMS}: {e}"))?;
    for name in names {
        let digest = sha(&dir.join(name))?;
        if name != SUMS && !text.lines().any(|l| l == format!("{digest}  {name}")) {
            return Err(format!("{name} does not match {SUMS}"));
        }
        if asset(&release, name)?["digest"] != format!("sha256:{digest}") {
            return Err(format!("GitHub digest mismatch for {name}"));
        }
    }
    println!("Verified {tag} checksums and all GitHub asset digests");
    Ok(())
}

pub(super) fn size(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / 1048576.)
}

fn difference(label: &str, old: u64, new: u64) {
    println!(
        "{label}: {} → {} ({:+.1} MiB){}",
        size(old),
        size(new),
        (new as f64 - old as f64) / 1048576.,
        if new > old { "  increased" } else { "" }
    );
}

/// Compares the candidate's downloads in `dir` with the latest stable release.
pub(super) fn report(repo: &str, dir: &Path, version: &str) -> Result<(), String> {
    let last = github::api(repo, "releases/latest")?;
    let tag = last["tag_name"].as_str().ok_or("no stable tag")?;
    let previous = super::version(tag)?.to_string();
    println!("Compared to {tag}");
    for (label, (old, new)) in ["MSI installer", "Portable ZIP"]
        .into_iter()
        .zip(files(&previous).into_iter().zip(files(version)))
    {
        let old = asset(&last, &old)?["size"]
            .as_u64()
            .ok_or_else(|| format!("missing size for {old}"))?;
        let new = dir.join(&new).metadata().map_err(|e| format!("{new}: {e}"))?;
        difference(label, old, new.len());
    }
    Ok(())
}
