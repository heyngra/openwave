use super::{artifacts, check_head, git, github, pr, version};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
};

const PORT: u16 = 8090;

/// Puts the version files back however the build ends.
struct Restore(Vec<(PathBuf, String)>);

impl Drop for Restore {
    fn drop(&mut self) {
        for (path, text) in &self.0 {
            if let Err(e) = fs::write(path, text) {
                eprintln!("could not restore {}: {e}", path.display());
            }
        }
    }
}

fn set_versions(version: &str) -> Result<Restore, String> {
    let mut restore = Restore(vec![]);
    for (name, bump) in [
        ("Cargo.toml", pr::manifest_version as fn(&str, &str) -> _),
        ("Cargo.lock", pr::lock_version),
    ] {
        let path = crate::root().join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("{name}: {e}"))?;
        let updated = bump(&text, version)?;
        fs::write(&path, updated).map_err(|e| format!("{name}: {e}"))?;
        restore.0.push((path, text));
    }
    Ok(restore)
}

fn build(version: &str, dest: &Path) -> Result<(), String> {
    let branch = git(&["branch", "--show-current"])?;
    let head = git(&["rev-parse", "HEAD"])?;
    check_head(&branch, &head)?;
    let _restore = set_versions(version)?;
    for script in ["streamdeck-plugin/pack.ps1", "packaging/build-windows.ps1"] {
        crate::run(
            Command::new("pwsh").args(["-NoProfile", "-File", script]).current_dir(crate::root()),
        )?;
    }
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let release = crate::root().join("target/windows-release");
    let mut sums = String::new();
    for name in artifacts::files(version) {
        let path = dest.join(&name);
        fs::copy(release.join(&name), &path).map_err(|e| format!("{name}: {e}"))?;
        sums += &format!("{}  {name}\n", artifacts::sha(&path)?);
    }
    fs::write(dest.join(artifacts::SUMS), sums).map_err(|e| e.to_string())
}

/// The release the updater is offered.
fn feed(dir: &Path, version: &str) -> Result<String, String> {
    let assets = artifacts::files(version)
        .iter()
        .map(|name| {
            let size = dir.join(name).metadata().map_err(|e| format!("{name}: {e}"))?.len();
            Ok(json!({
                "name": name,
                "size": size,
                "browser_download_url": format!("http://127.0.0.1:{PORT}/{name}"),
            }))
        })
        .collect::<Result<Vec<Value>, String>>()?;
    Ok(json!({
        "tag_name": format!("v{version}"),
        "prerelease": version.contains('-'),
        "body": format!("- Local test release {version}\n- Served by cargo x release candidate"),
        "published_at": "2026-01-01T00:00:00Z",
        "assets": assets,
    })
    .to_string())
}

fn answer(mut stream: TcpStream, dir: &Path, version: &str, feed: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut header = String::new();
    while reader.read_line(&mut header)? > 2 {
        header.clear();
    }
    let path = request.split(' ').nth(1).unwrap_or_default();
    let head = |stream: &mut TcpStream, status: &str, length: u64| {
        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")
    };
    // The stable channel asks for the latest release, the others for the list.
    if path == "/releases/latest" || path.starts_with("/releases?") {
        let body = if path == "/releases/latest" { feed.to_owned() } else { format!("[{feed}]") };
        head(&mut stream, "200 OK", body.len() as u64)?;
        stream.write_all(body.as_bytes())
    } else if let Some(name) =
        artifacts::files(version).iter().find(|name| path.strip_prefix('/') == Some(name.as_str()))
    {
        let mut file = fs::File::open(dir.join(name))?;
        head(&mut stream, "200 OK", file.metadata()?.len())?;
        std::io::copy(&mut file, &mut stream)?;
        Ok(())
    } else {
        head(&mut stream, "404 Not Found", 0)
    }
}

fn serve(dir: &Path, version: &str) -> Result<(), String> {
    let feed = feed(dir, version)?;
    let listener = TcpListener::bind(("127.0.0.1", PORT)).map_err(|e| e.to_string())?;
    println!("Serving OpenWave {version} from {}", dir.display());
    println!("Start the installed app with OPENWAVE_UPDATE_FEED=http://127.0.0.1:{PORT}");
    println!("Press Ctrl+C to stop");
    for stream in listener.incoming().flatten() {
        if let Err(e) = answer(stream, dir, version, &feed) {
            eprintln!("request failed: {e}");
        }
    }
    Ok(())
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let Some((name, rest)) = args.split_first() else {
        return Err("candidate needs a version".into());
    };
    let v = version(name)?.to_string();
    let serving = match rest {
        [] => false,
        [flag] if flag == "--serve" => true,
        _ => return Err("usage: cargo x release candidate VERSION [--serve]".into()),
    };
    let dest = crate::root().join("dist/candidates").join(&v);
    build(&v, &dest)?;
    println!("Candidate in {}", dest.display());
    if let Err(e) = github::origin().and_then(|repo| artifacts::report(&repo, &dest, &v)) {
        eprintln!("Size baseline unavailable: {e}");
    }
    if serving { serve(&dest, &v) } else { Ok(()) }
}
