use super::{
    ACCENT, BG, Frame, KeyCode, Notes, Paragraph, Repo, TextArea, Ui, Version, Wrap, panel,
};
use crate::release::{
    github,
    notes::{Commit, group},
};
use ratatui::prelude::*;
use ratatui::widgets::{List, ListItem, ListState};
use std::io::{self, Write};
use std::process::Command;

const HELP: &str = "Release\n  ↑ ↓  Select a bump or enter a custom version\n  C    Toggle formatting and Clippy.\n  P    Toggle push      W   Watch and verify\n  H    GitHub history   ← →  Browse releases\n\nChangelog\n  The update card shows the first 4 lines that are not headings.\n  F2   Save draft       F3  Load draft for this version\n  F4   Pick commits     Ctrl+E  External editor\n  Ctrl+Z  Undo          PgUp/Dn  Scroll preview\n\nReview\n  T    Toggle local tests in dry runs. No branch or PR.\n  Type the exact tag and press Enter to continue.\n  Tab / Shift+Tab  Switch tabs     Esc  Close or cancel";

pub(super) enum Overlay {
    Help,
    History { pages: Vec<String>, index: usize, scroll: u16 },
    Picker { rows: Vec<Commit>, index: usize, edit: Option<Box<TextArea<'static>>> },
}

impl Overlay {
    pub fn draw(&self, f: &mut Frame) {
        let area = f.area().inner(Margin::new(1, 1));
        match self {
            Self::Help => {
                f.render_widget(Paragraph::new(HELP).block(panel(" Shortcuts   Esc Close ")), area)
            }
            Self::History { pages, index, scroll } => f.render_widget(
                Paragraph::new(pages[*index].as_str())
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(panel(" History   ← → Release   ↑ ↓ Scroll   Esc Close ")),
                area,
            ),
            Self::Picker { rows, index, edit } => {
                let [list, box_area] =
                    Layout::vertical([Constraint::Fill(1), Constraint::Length(3)]).areas(area);
                let items = rows.iter().map(|r| {
                    ListItem::new(format!("[{}] {}", if r.included { "x" } else { " " }, r.text))
                });
                let mut state = ListState::default().with_selected(Some(*index));
                f.render_stateful_widget(
                    List::new(items)
                        .block(panel(" Commit picker   Space Toggle   E Rewrite   Esc Cancel "))
                        .highlight_style(Style::new().bg(ACCENT).fg(BG)),
                    list,
                    &mut state,
                );
                if let Some(editor) = edit {
                    f.render_widget(editor.as_ref(), box_area);
                } else {
                    f.render_widget(
                        Paragraph::new("Enter replaces your Markdown with the selected commits.")
                            .fg(ACCENT),
                        box_area,
                    );
                }
            }
        }
    }
}

impl Ui {
    pub(super) fn overlay_key(&mut self, key: crossterm::event::KeyEvent) {
        use KeyCode::*;
        match self.overlay.as_mut().unwrap() {
            Overlay::Help => self.overlay = None,
            Overlay::History { pages, index, scroll } => match key.code {
                Esc => self.overlay = None,
                Left | Right => {
                    *index = (*index + if key.code == Right { 1 } else { pages.len() - 1 })
                        % pages.len();
                    *scroll = 0;
                }
                Down => *scroll = scroll.saturating_add(1),
                Up => *scroll = scroll.saturating_sub(1),
                _ => {}
            },
            Overlay::Picker { rows, index, edit } => {
                if let Some(editor) = edit {
                    match key.code {
                        Esc => *edit = None,
                        Enter => {
                            let text = editor.lines().join(" ");
                            if !text.trim().is_empty() {
                                rows[*index].text = text;
                                rows[*index].included = true;
                                *edit = None;
                            }
                        }
                        _ => {
                            editor.input(key);
                        }
                    }
                    return;
                }
                match key.code {
                    Esc => self.overlay = None,
                    Up => *index = index.saturating_sub(1),
                    Down => *index = (*index + 1).min(rows.len() - 1),
                    Char(' ') => rows[*index].included = !rows[*index].included,
                    Char('e') => {
                        let mut editor = TextArea::from([rows[*index].text.as_str()]);
                        editor.set_block(panel(" Rewrite   Enter Save "));
                        *edit = Some(Box::new(editor));
                    }
                    Enter => {
                        let body = group(rows);
                        self.picked = Some((self.selection.clone(), rows.clone()));
                        self.overlay = None;
                        self.set_text(&body, true);
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn history(&mut self, repo: &Repo) -> Result<(), String> {
        let slug = repo.github.as_deref().ok_or("History requires a GitHub remote")?;
        self.overlay =
            Some(Overlay::History { pages: github::history(slug)?, index: 0, scroll: 0 });
        Ok(())
    }

    pub(super) fn picker(
        &mut self,
        repo: &Repo,
        notes: &mut Notes,
        v: &Version,
    ) -> Result<(), String> {
        let rows = if let Some((tag, rows)) = &self.picked
            && tag == &self.selection
        {
            rows.clone()
        } else {
            notes.commits(&repo.merged, v, &repo.head)?.to_vec()
        };
        if rows.is_empty() {
            return Err("No commits since the previous release".into());
        }
        self.overlay = Some(Overlay::Picker { rows, index: 0, edit: None });
        Ok(())
    }

    pub(super) fn draft(&mut self, save: bool) -> Result<(), String> {
        let dir = crate::root().join(".local/releases/drafts");
        let path = dir.join(format!("{}.md", self.selection));
        if save {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
            file.write_all(self.editor.lines().join("\n").as_bytes()).map_err(|e| e.to_string())?;
            file.persist(&path).map_err(|e| e.to_string())?;
            self.message = format!("Draft saved for {}", self.selection);
        } else {
            let body =
                std::fs::read_to_string(path).map_err(|e| format!("Cannot load draft: {e}"))?;
            self.set_text(&body, true);
            self.message = format!("Draft loaded for {}", self.selection);
        }
        Ok(())
    }

    pub(super) fn external(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
    ) -> Result<(), String> {
        let editor = crate::release::git(&["var", "GIT_EDITOR"])?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let path = dir.path().join("notes.md");
        std::fs::write(&path, self.editor.lines().join("\n")).map_err(|e| e.to_string())?;
        crossterm::execute!(io::stdout(), super::DisableBracketedPaste)
            .map_err(|e| e.to_string())?;
        ratatui::restore();
        let exit = Command::new("sh")
            .args(["-c", &format!("exec {editor} \"$1\""), "openwave-editor"])
            .arg(&path)
            .status();
        *terminal = ratatui::init();
        crossterm::execute!(io::stdout(), super::EnableBracketedPaste)
            .map_err(|e| e.to_string())?;
        if !exit.map_err(|e| format!("Cannot start editor: {e}"))?.success() {
            return Err("Editor exited unsuccessfully; notes unchanged".into());
        }
        self.set_text(&std::fs::read_to_string(path).map_err(|e| e.to_string())?, true);
        Ok(())
    }
}
