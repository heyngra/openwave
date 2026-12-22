use super::{Channel, NOTE_LINES, Options, Repo, Version, first_lines, notes::Notes, versions};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui::{
    prelude::*,
    widgets::{Block, Paragraph, Wrap},
};
use ratatui_textarea::TextArea;
use std::io;

mod extra;
use extra::Overlay;
const BG: Color = Color::Rgb(14, 15, 20);
const SURFACE: Color = Color::Rgb(23, 25, 32);
const ACCENT: Color = Color::Rgb(94, 196, 207);
const TEXT: Color = Color::Rgb(236, 238, 244);
const DIM: Color = Color::Rgb(163, 168, 184);
const WARN: Color = Color::Rgb(246, 192, 103);
const CHOICES: [&str; 7] = ["patch", "minor", "major", "beta", "rc", "stable", "custom"];

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .title(title)
        .border_style(Style::new().fg(DIM))
        .title_style(Style::new().fg(ACCENT).bold())
        .bg(SURFACE)
}

#[derive(Default)]
struct Ui {
    tab: usize,
    selected: usize,
    custom: String,
    editor: TextArea<'static>,
    edited: bool,
    confirm: String,
    scroll: u16,
    message: String,
    overlay: Option<Overlay>,
    selection: String,
    picked: Option<(String, Vec<super::notes::Commit>)>,
}

impl Ui {
    fn target(&self, tags: &[Version]) -> Result<Version, String> {
        let choice = CHOICES[self.selected];
        versions::next(tags, if choice == "custom" { &self.custom } else { choice })
    }

    fn load(&mut self, repo: &Repo, notes: &mut Notes, target: &Version) -> Result<(), String> {
        self.selection = format!("v{target}");
        if !self.edited {
            let text = notes.generate(&repo.merged, target, &repo.head)?;
            self.set_text(&text, false);
        }
        Ok(())
    }
    fn set_text(&mut self, text: &str, edited: bool) {
        self.edited = edited;
        self.editor = TextArea::from(text.lines());
        self.editor.set_cursor_line_style(Style::new().bg(Color::Rgb(31, 34, 43)));
        self.editor.set_cursor_style(Style::new().bg(ACCENT).fg(BG));
        self.editor.set_block(panel(" Markdown "));
        self.scroll = 0;
    }

    fn draw(&self, f: &mut Frame, repo: &Repo, opts: &Options) {
        let area = f.area();
        f.render_widget(Block::default().bg(BG).fg(TEXT), area);
        if area.width < 72 || area.height < 22 {
            f.render_widget(
                Paragraph::new("Resize to at least 72 × 22 or press Esc to cancel.").fg(WARN),
                area,
            );
            return;
        }
        if let Some(view) = &self.overlay {
            view.draw(f);
            return;
        }
        let compact = self.tab == 2 && area.height < 26;
        let [title, context, content, alert, footer] = Layout::vertical([
            Constraint::Length(if self.tab == 2 { 1 } else { 2 }),
            Constraint::Length(if compact {
                3
            } else if self.tab == 2 {
                4
            } else {
                2
            }),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area.inner(Margin::new(1, 0)));
        let mut tabs = vec![Span::styled(" OpenWave   ", Style::new().bold().fg(ACCENT))];
        for (i, name) in [" Release ", " Changelog ", " Review "].iter().enumerate() {
            tabs.push(Span::styled(
                *name,
                if i == self.tab {
                    Style::new().fg(BG).bg(ACCENT).bold()
                } else {
                    Style::new().fg(DIM)
                },
            ));
        }
        if opts.dry {
            tabs.push("   DRY RUN".fg(WARN));
        }
        f.render_widget(Line::from(tabs), title);
        let status = Line::from(repo.status()).fg(if repo.dirty { WARN } else { TEXT });
        if compact {
            let heading = format!(" Repository: {} ", repo.sync);
            f.render_widget(Paragraph::new(status).block(panel(&heading)), context);
        } else {
            let lines = Paragraph::new(vec![status, Line::from(repo.sync.clone()).fg(DIM)]);
            f.render_widget(
                if self.tab == 2 { lines.block(panel(" Repository ")) } else { lines },
                context,
            );
        }
        let tags = repo.tags(opts.local);
        let target = self.target(&tags);
        let hint = match self.tab {
            0 => {
                let [choices, details] =
                    Layout::horizontal([Constraint::Percentage(45), Constraint::Fill(1)])
                        .areas(content);
                let mut lines = vec![Line::default()];
                for (i, name) in CHOICES.iter().enumerate() {
                    let value = if *name == "custom" {
                        format!("{}{}", self.custom, if i == self.selected { "▏" } else { "" })
                    } else {
                        versions::next(&tags, name)
                            .map_or_else(|_| "none".into(), |v| format!("v{v}"))
                    };
                    let line = Line::from(format!("  {name:8} {value}"));
                    lines.push(if i == self.selected {
                        line.bg(ACCENT).fg(BG).bold()
                    } else {
                        line
                    });
                }
                lines.extend([
                    Line::default(),
                    format!("  [C] Native   {}", if opts.skip { "off" } else { "on" }).into(),
                    format!("  [P] Push     {}", if opts.local { "off" } else { &opts.remote })
                        .into(),
                    format!("  [W] Watch    {}", if opts.watch { "on" } else { "off" }).into(),
                ]);
                f.render_widget(Paragraph::new(lines).block(panel(" Version ")), choices);
                let mut info = vec![];
                for c in Channel::ALL {
                    let last = |tags: &[Version]| {
                        versions::latest(tags, c).map_or_else(|| "none".into(), |v| v.to_string())
                    };
                    info.push(Line::from(format!(" {} ", versions::label(c))).fg(ACCENT));
                    info.push(Line::from(format!(
                        " Local {}   Remote {}",
                        last(&repo.local),
                        last(&repo.remote)
                    )));
                    info.push(Line::default());
                }
                info.push(Line::from(repo.workflow.clone()).fg(DIM));
                f.render_widget(
                    Paragraph::new(info)
                        .wrap(Wrap { trim: false })
                        .block(panel(" Release channels ")),
                    details,
                );
                "↑↓ Version   C/P/W Options   H History   ? Help   Enter Next   Esc Exit"
            }
            1 => {
                let [edit, preview] =
                    Layout::horizontal([Constraint::Percentage(50), Constraint::Fill(1)])
                        .areas(content);
                f.render_widget(&self.editor, edit);
                let body = self.editor.lines().join("\n");
                let summary = CardPreview::new(&body);
                let [card, full] =
                    Layout::vertical([Constraint::Length(summary.height()), Constraint::Min(1)])
                        .areas(preview);
                summary.draw(f, card);
                let lines = body.lines().map(markdown_line).collect::<Vec<_>>();
                f.render_widget(
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .scroll((self.scroll, 0))
                        .block(panel(" All changes ")),
                    full,
                );
                "F2 Save  F3 Load  F4 Commits  Ctrl+E Editor  F1 Help  Tab Review"
            }
            _ => {
                let summary = CardPreview::new(&self.editor.lines().join("\n"));
                let [plan, channels, card] = Layout::vertical([
                    Constraint::Min(5),
                    Constraint::Length(5),
                    Constraint::Length(summary.height()),
                ])
                .areas(content);
                let tag = target.as_ref().map(|v| format!("v{v}")).unwrap_or_default();
                let destination = if opts.local {
                    "Local release branch only".to_owned()
                } else {
                    format!(
                        "release/{tag} → PR into {}/master{}",
                        opts.remote,
                        if opts.watch { ", watch and verify" } else { "" }
                    )
                };
                let row = |label: &'static str, value: String| {
                    Line::from(vec![format!(" {label:<12}").fg(DIM), value.fg(TEXT)])
                };
                let heading = format!(" Release plan: OpenWave {tag} ");
                f.render_widget(
                    Paragraph::new(vec![
                        row("Destination", destination),
                        row("Checks", opts.checks_label().into()),
                        row(
                            "GitHub",
                            if opts.local { "Offline".into() } else { repo.workflow.clone() },
                        ),
                    ])
                    .block(panel(&heading))
                    .wrap(Wrap { trim: false }),
                    plan,
                );
                if let Ok(v) = &target {
                    let rows = super::simulation(repo, v, opts.local)
                        .into_iter()
                        .map(|change| {
                            let color = match change.result {
                                "update" => ACCENT,
                                "superseded" => WARN,
                                _ => DIM,
                            };
                            Line::from(vec![
                                format!(" {:<19}", change.channel).fg(TEXT),
                                format!("{:<15}", change.before).fg(DIM),
                                " →  ".fg(DIM),
                                format!("{:<16}", change.after).fg(color),
                                change.result.fg(color).bold(),
                            ])
                        })
                        .collect::<Vec<_>>();
                    f.render_widget(
                        Paragraph::new(rows).block(panel(" Update channels, current → planned ")),
                        channels,
                    );
                }
                summary.draw(f, card);
                if opts.dry {
                    "T Toggle tests   Enter Continue   Shift+Tab Edit   Esc Cancel"
                } else {
                    "Enter Confirm   Shift+Tab Edit   Tab Options   Esc Cancel"
                }
            }
        };
        let blocked = self.tab == 2 && !opts.dry && (repo.dirty || repo.branch.is_empty());
        let status = if !self.message.is_empty() {
            self.message.clone()
        } else if blocked {
            "A clean, checked-out branch is required".into()
        } else if self.tab == 2 && opts.dry {
            if opts.test {
                "Tests ON.  Enter runs local checks.  No branch or PR.".into()
            } else {
                "Tests OFF.  Enter prints the plan.  No branch or PR.".into()
            }
        } else if self.tab == 2 {
            target.map_or_else(|e| e, |v| format!("Type v{v} to confirm   {}▏", self.confirm))
        } else {
            target.map_or_else(|e| e, |v| format!("OpenWave {v}"))
        };
        f.render_widget(
            Line::from(status).fg(if self.message.is_empty() && !blocked { ACCENT } else { WARN }),
            alert,
        );
        f.render_widget(Line::from(hint).fg(DIM), footer);
    }
}

struct CardPreview {
    lines: Vec<Line<'static>>,
}

impl CardPreview {
    fn new(notes: &str) -> Self {
        let lines = first_lines(notes, NOTE_LINES)
            .into_iter()
            .map(|line| Line::from(format!(" • {line}")))
            .collect();
        Self { lines }
    }

    fn height(&self) -> u16 {
        2 + NOTE_LINES as u16
    }

    fn draw(self, f: &mut Frame, area: Rect) {
        f.render_widget(Paragraph::new(self.lines).block(panel(" Update card ")), area);
    }
}

fn markdown_line(raw: &str) -> Line<'static> {
    let text = raw.trim_start();
    if text.starts_with('#') {
        return Line::from(text.trim_start_matches('#').trim_start().to_owned()).bold().fg(ACCENT);
    }
    match text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
        Some(item) => Line::from(format!("• {item}")),
        None => Line::from(raw.to_owned()),
    }
}

pub(super) fn run(
    repo: &Repo,
    opts: &mut Options,
    notes: &mut Notes,
) -> Result<Option<(Version, String)>, String> {
    let mut terminal = ratatui::init();
    let result = events(&mut terminal, repo, opts, notes);
    let _ = crossterm::execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

fn events(
    terminal: &mut ratatui::DefaultTerminal,
    repo: &Repo,
    opts: &mut Options,
    notes: &mut Notes,
) -> Result<Option<(Version, String)>, String> {
    let mut ui = Ui::default();
    let local_only = opts.local;
    crossterm::execute!(io::stdout(), EnableBracketedPaste).map_err(|e| e.to_string())?;
    loop {
        terminal.draw(|f| ui.draw(f, repo, opts)).map_err(|e| e.to_string())?;
        let key = match event::read().map_err(|e| e.to_string())? {
            Event::Key(k) if k.kind != KeyEventKind::Release => k,
            Event::Paste(text) if ui.tab == 1 && ui.overlay.is_none() => {
                ui.edited = true;
                ui.editor.insert_str(text.replace("\r\n", "\n"));
                continue;
            }
            _ => continue,
        };
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == Char('c') {
            return Ok(None);
        }
        if ui.overlay.is_some() {
            ui.overlay_key(key);
            continue;
        }
        if key.code == F(1) || (ui.tab == 0 && key.code == Char('?')) {
            ui.overlay = Some(Overlay::Help);
            continue;
        }
        if key.code == Esc {
            return Ok(None);
        }
        let size = terminal.size().map_err(|e| e.to_string())?;
        if size.width < 72 || size.height < 22 {
            continue;
        }
        ui.message.clear();
        let tags = repo.tags(opts.local);
        let action = match (ui.tab, key.code) {
            (0, Char('h' | 'H')) => Some(ui.history(repo)),
            (1, F(2)) => Some(ui.draft(true)),
            (1, F(3)) => Some(ui.draft(false)),
            (1, F(4)) => Some(ui.picker(repo, notes, &ui.target(&tags)?)),
            (1, Char('e')) if ctrl => Some(ui.external(terminal)),
            _ => None,
        };
        if let Some(result) = action {
            if let Err(e) = result {
                ui.message = e;
            }
            continue;
        }
        if matches!(key.code, Tab | BackTab) || (ui.tab == 0 && key.code == Enter) {
            let next = if key.code == BackTab { (ui.tab + 2) % 3 } else { (ui.tab + 1) % 3 };
            if ui.tab == 0 {
                match ui.target(&tags) {
                    Ok(v) => ui.load(repo, notes, &v)?,
                    Err(e) => {
                        ui.message = e;
                        continue;
                    }
                }
            }
            ui.confirm.clear();
            ui.tab = next;
            continue;
        }
        match ui.tab {
            0 => match key.code {
                Up => ui.selected = (ui.selected + CHOICES.len() - 1) % CHOICES.len(),
                Down => ui.selected = (ui.selected + 1) % CHOICES.len(),
                Backspace if CHOICES[ui.selected] == "custom" => {
                    ui.custom.pop();
                }
                Char(c)
                    if CHOICES[ui.selected] == "custom"
                        && (c.is_ascii_digit() || "v.-betarc".contains(c))
                        && !ctrl =>
                {
                    ui.custom.push(c)
                }
                Char('c' | 'C') => opts.skip = !opts.skip,
                Char('p' | 'P') if local_only => ui.message = "Push disabled by --no-push".into(),
                Char('p' | 'P') => {
                    opts.local = !opts.local;
                    if opts.local {
                        opts.watch = false;
                    }
                }
                Char('w' | 'W') if opts.local || !repo.can_watch => {
                    ui.message = "Enable push and authenticate gh for monitoring".into()
                }
                Char('w' | 'W') => opts.watch = !opts.watch,
                _ => {}
            },
            1 => match key.code {
                PageDown => ui.scroll = ui.scroll.saturating_add(5),
                PageUp => ui.scroll = ui.scroll.saturating_sub(5),
                _ => {
                    if ui.editor.input(key) {
                        ui.edited = true;
                    }
                }
            },
            _ => match key.code {
                Char('t' | 'T') if opts.dry => opts.test = !opts.test,
                Enter => {
                    let v = ui.target(&tags)?;
                    let body = ui.editor.lines().join("\n");
                    if body.trim().is_empty() {
                        ui.message = "Enter release notes on the Changelog tab".into();
                    } else if !opts.dry && (repo.dirty || repo.branch.is_empty()) {
                        ui.message = "Commit tracked changes on a branch first".into();
                    } else if !opts.dry && ui.confirm != format!("v{v}") {
                        ui.message = "Type the exact tag before confirming".into();
                    } else {
                        return Ok(Some((v, body)));
                    }
                }
                Char(c) if !opts.dry => ui.confirm.push(c),
                Backspace => {
                    ui.confirm.pop();
                }
                _ => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repo() -> Repo {
        Repo {
            branch: "master".into(),
            head: "abc1234567".into(),
            dirty: false,
            merged: vec![],
            local: vec![],
            remote: vec![],
            master: None,
            sync: "in sync".into(),
            github: None,
            workflow: "local only".into(),
            can_watch: false,
        }
    }
    #[test]
    fn beta_cannot_displace_a_newer_rc() {
        let mut repo = repo();
        repo.remote = vec![Version::parse("1.0.0").unwrap(), Version::parse("1.1.0-rc.1").unwrap()];
        let lines =
            super::super::simulation(&repo, &Version::parse("1.1.0-beta.3").unwrap(), false);
        assert!(lines[0].result == "unchanged");
        assert!(lines[1].result == "unchanged");
        assert!(lines[2].after == "1.1.0-rc.1" && lines[2].result == "superseded");
        assert!(
            super::super::simulation(&repo, &Version::new(1, 1, 0), false)
                .iter()
                .all(|l| l.result == "update")
        );
    }
    #[test]
    fn dry_review_shows_check_mode_even_with_uncommitted_changes() {
        let mut repo = repo();
        repo.dirty = true;
        let ui = Ui { tab: 2, ..Ui::default() };
        let mut terminal = Terminal::new(backend::TestBackend::new(72, 22)).unwrap();
        for (test, expected) in [(false, "Tests OFF"), (true, "Tests ON")] {
            let opts = Options { dry: true, test, ..Options::default() };
            terminal.draw(|f| ui.draw(f, &repo, &opts)).unwrap();
            let screen =
                terminal.backend().buffer().content.iter().map(|c| c.symbol()).collect::<String>();
            for label in [
                expected,
                "No branch or PR",
                "T Toggle tests",
                opts.checks_label(),
                "Release candidate",
                "Update card",
            ] {
                assert!(screen.contains(label), "{label} missing in {screen}");
            }
        }
    }

    #[test]
    fn all_tabs_render_at_minimum_size() {
        let repo = repo();
        let mut ui = Ui::default();
        ui.editor
            .insert_str("# Movie night\nGrab some popcorn.\n\n## Highlights\n\n- **New** controls\n- Two\n- Three");
        let mut terminal = Terminal::new(backend::TestBackend::new(72, 22)).unwrap();
        for (i, text) in ["Release channels", "• Two", "Release plan"].iter().enumerate() {
            ui.tab = i;
            terminal.draw(|f| ui.draw(f, &repo, &Options::default())).unwrap();
            let screen =
                terminal.backend().buffer().content.iter().map(|c| c.symbol()).collect::<String>();
            assert!(screen.contains(text), "{screen}");
            if i != 0 {
                assert!(
                    screen.contains("Grab some popcorn.") && screen.contains("• Three"),
                    "{screen}"
                );
            }
            if i == 2 {
                assert!(
                    screen.contains("Type v")
                        && screen.contains("Formatting and Clippy")
                        && screen.contains("Repository")
                        && screen.contains("Update channels")
                        && screen.contains("Update card"),
                    "{screen}"
                );
            }
        }
    }
}
