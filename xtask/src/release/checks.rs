use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    prelude::*,
    widgets::{Block, Paragraph},
};
use std::{
    fs::File,
    io::{IsTerminal, Read},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn bash_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    s.strip_prefix("//?/").unwrap_or(&s).to_owned()
}

fn act(head: &str, receipt: &Path) -> Command {
    let root = crate::root();
    let local = root.join(".local/act").join(format!("act{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = if local.is_file() { Command::new(local) } else { Command::new("act") };
    cmd.current_dir(&root)
        .args([
            "workflow_dispatch",
            "-W",
            "xtask/release-tests.yml",
            "-j",
            "release-tests",
            "-P",
            "openwave-local=-self-hosted",
            "--no-cache-server",
        ])
        .args([
            "--env",
            &format!("OPENWAVE_ROOT={}", bash_path(&root)),
            "--env",
            &format!("OPENWAVE_TEST_HEAD={head}"),
            "--env",
            &format!("OPENWAVE_RECEIPT={}", bash_path(receipt)),
        ]);
    for flag in ["--secret-file", "--env-file", "--var-file", "--input-file"] {
        cmd.arg(flag).arg(receipt.with_extension("unused"));
    }
    cmd
}

fn receipt_ok(path: &Path, head: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).as_deref().ok() != Some(head) {
        return Err("act did not confirm the test job completed for this commit".into());
    }
    Ok(())
}

pub(super) fn run(
    head: &str,
    native: bool,
    require_act: bool,
    interactive: bool,
) -> Result<(), String> {
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let receipt = temp.path().join("passed");
    let mut jobs = vec![];
    if native {
        let xtask = |args: &[&str]| {
            let mut c = crate::cargo(args);
            c.args(["--manifest-path", "xtask/Cargo.toml"]);
            c
        };
        let clippy = ["clippy", "--locked", "--all-targets"];
        let mut app_clippy = crate::cargo(&clippy);
        app_clippy.args(["--", "-D", "warnings"]);
        let mut xtask_clippy = xtask(&clippy);
        xtask_clippy.args(["--", "-D", "warnings"]);
        jobs.push(("Formatting", crate::cargo(&["fmt", "--check"])));
        jobs.push((
            "xtask formatting",
            crate::cargo(&["fmt", "--manifest-path", "xtask/Cargo.toml", "--check"]),
        ));
        jobs.push(("Clippy", app_clippy));
        jobs.push(("xtask clippy", xtask_clippy));
    }
    if require_act {
        jobs.push(("act, full release checks", act(head, &receipt)));
    }
    if jobs.is_empty() {
        return Ok(());
    }
    if interactive && std::io::stdout().is_terminal() {
        let mut terminal = ratatui::init();
        let result = dashboard(&mut terminal, &mut jobs, temp.path());
        ratatui::restore();
        result?;
    } else {
        for (name, cmd) in &mut jobs {
            crate::run(cmd).map_err(|e| format!("{name} failed: {e}"))?;
            println!("✓ {name} passed");
        }
    }
    if require_act {
        receipt_ok(&receipt, head)?;
    }
    Ok(())
}

fn dashboard(
    terminal: &mut ratatui::DefaultTerminal,
    jobs: &mut [(&str, Command)],
    dir: &Path,
) -> Result<(), String> {
    let names = jobs.iter().map(|(name, _)| name.to_string()).collect::<Vec<_>>();
    let mut expanded = false;
    let mut elapsed = vec![];
    let mut scroll = 0usize;
    for (i, (name, cmd)) in jobs.iter_mut().enumerate() {
        let log = dir.join(format!("{i}.log"));
        let start = Instant::now();
        let output = File::create(&log).map_err(|e| e.to_string())?;
        let mut reader = File::open(&log).map_err(|e| e.to_string())?;
        let mut child = cmd
            .stdout(output.try_clone().map_err(|e| e.to_string())?)
            .stderr(output)
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {name}: {e}"))?;
        let mut bytes = Vec::new();
        loop {
            let status = child.try_wait().map_err(|e| e.to_string())?;
            reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            if bytes.len() > 512 * 1024 {
                bytes.drain(..bytes.len() - 256 * 1024);
            }
            let text = String::from_utf8_lossy(&bytes);
            if let Some(status) = status {
                if !status.success() {
                    return Err(format!("{name} failed ({status})\n{text}"));
                }
                elapsed.push(start.elapsed().as_secs());
                break;
            }
            terminal
                .draw(|f| {
                    let [header, logs, footer] = Layout::vertical([
                        Constraint::Length(2 + names.len() as u16),
                        Constraint::Min(1),
                        Constraint::Length(1),
                    ])
                    .areas(f.area());
                    let mut lines = vec![
                        Line::from(" OpenWave   Release checks").cyan().bold(),
                        Line::default(),
                    ];
                    for (j, label) in names.iter().enumerate() {
                        lines.push(if j == i {
                            Line::from(format!(" ▶ {label}   {}s", start.elapsed().as_secs()))
                                .cyan()
                        } else if j < i {
                            Line::from(format!(" ✓ {label}   {}s", elapsed[j])).green()
                        } else {
                            Line::from(format!("   {label}")).dark_gray()
                        });
                    }
                    f.render_widget(Paragraph::new(lines), header);
                    let count = usize::from(logs.height.saturating_sub(2));
                    let rows = if expanded { count } else { count.min(4) };
                    let mut tail = text.lines().rev().skip(scroll).take(rows).collect::<Vec<_>>();
                    tail.reverse();
                    f.render_widget(
                        Paragraph::new(tail.join("\n")).block(Block::bordered().title(" Output ")),
                        logs,
                    );
                    f.render_widget(
                        Line::from(
                            " L Expand / collapse    PgUp/Dn Scroll    End Follow    Esc Cancel",
                        )
                        .cyan(),
                        footer,
                    );
                })
                .map_err(|e| e.to_string())?;
            if event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())?
                && let Event::Key(key) = event::read().map_err(|e| e.to_string())?
                && key.kind != KeyEventKind::Release
            {
                match key.code {
                    KeyCode::Esc => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("cancelled before opening the pull request".into());
                    }
                    KeyCode::Char('l' | 'L') => expanded = !expanded,
                    KeyCode::PageUp => {
                        scroll = (scroll + 8).min(text.lines().count().saturating_sub(1))
                    }
                    KeyCode::PageDown => scroll = scroll.saturating_sub(8),
                    KeyCode::End => scroll = 0,
                    _ => {}
                }
            }
        }
        scroll = 0;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_stale_act_result_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result");
        assert!(receipt_ok(&path, "abc").is_err());
        std::fs::write(&path, "def").unwrap();
        assert!(receipt_ok(&path, "abc").is_err());
        assert!(receipt_ok(&path, "def").is_ok());
    }

    #[test]
    fn bash_path_normalizes_separators_and_verbatim_prefix() {
        assert_eq!(
            bash_path(Path::new(r"\\?\E:\Github\openwave\target\debug\xtask.exe")),
            "E:/Github/openwave/target/debug/xtask.exe"
        );
        assert_eq!(bash_path(Path::new(r"E:\Github\openwave")), "E:/Github/openwave");
    }
}
