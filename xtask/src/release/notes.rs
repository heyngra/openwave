use super::{git, versions};
use semver::Version;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Notes {
    pub file: Option<String>,
    history: HashMap<Option<Version>, Vec<Commit>>,
}

impl Notes {
    pub fn generate(
        &mut self,
        merged: &[Version],
        target: &Version,
        head: &str,
    ) -> Result<String, String> {
        if let Some(text) = &self.file {
            return Ok(text.clone());
        }
        let body = group(self.commits(merged, target, head)?);
        Ok(if body.is_empty() { format!("OpenWave {target}") } else { body })
    }

    pub fn commits(
        &mut self,
        merged: &[Version],
        target: &Version,
        head: &str,
    ) -> Result<&[Commit], String> {
        let base = versions::previous(merged, target);
        if !self.history.contains_key(&base) {
            let range = base
                .as_ref()
                .map_or_else(|| head.to_owned(), |v| format!("refs/tags/v{v}..{head}"));
            let log = git(&["log", "--no-merges", "--format=%s", &range])?;
            self.history.insert(base.clone(), entries(&log));
        }
        Ok(&self.history[&base])
    }
}

#[derive(Clone)]
pub(super) struct Commit {
    pub text: String,
    pub included: bool,
    section: usize,
}

fn entries(log: &str) -> Vec<Commit> {
    log.lines()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && !s.starts_with("chore: release v") && !s.starts_with("Release v")
        })
        .map(|line| {
            let (prefix, summary) = line.split_once(": ").unwrap_or(("", line));
            let kind = prefix.split('(').next().unwrap_or("").trim_end_matches('!');
            let included = !(matches!(kind, "ci" | "build")
                || prefix.contains("(deps")
                || line.starts_with("Bump "));
            let (section, text) = match kind {
                "feat" | "feature" => (0, summary),
                "perf" | "improve" | "style" | "ui" => (1, summary),
                "fix" | "bugfix" | "revert" => (2, summary),
                "chore" | "refactor" | "docs" | "test" | "ci" | "build" => (3, summary),
                _ => (1, line),
            };
            Commit { text: text.to_owned(), included, section }
        })
        .collect()
}

pub(super) fn group(entries: &[Commit]) -> String {
    let mut groups: [Vec<String>; 4] = Default::default();
    for entry in entries.iter().filter(|e| e.included) {
        groups[entry.section].push(format!("- {}", entry.text));
    }
    ["What's new", "Improvements", "Bug fixes", "Technical changes"]
        .into_iter()
        .zip(groups)
        .filter(|(_, items)| !items.is_empty())
        .map(|(heading, items)| format!("## {heading}\n\n{}", items.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::update_notes::{NOTE_LINES, first_lines};
    #[test]
    fn picker_uses_current_selection_and_wording() {
        let mut rows = entries("feat: removed\nchore: release v0.1.0\nci: hidden");
        rows[0].included = false;
        rows[1].included = true;
        rows[1].text = "New build".into();
        assert_eq!(group(&rows), "## Technical changes\n\n- New build");
    }

    #[test]
    fn highlights_show_user_changes_first() {
        let body = group(&entries(
            "chore: tidy up\nci: skip docs\nbuild(deps): bump X\nfix(ui): fix input\nperf: faster seeking\nfeat(player)!: audio tracks",
        ));
        assert!(
            body.contains("## Technical changes")
                && !body.contains("skip docs")
                && !body.contains("bump X")
        );
        assert_eq!(
            first_lines(&body, NOTE_LINES),
            ["audio tracks", "faster seeking", "fix input", "tidy up"]
        );
    }
}
