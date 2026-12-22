//! Shared with `cargo x release`, so its update card preview matches the app.

pub const NOTE_LINES: usize = 4;

pub fn first_lines(notes: &str, max: usize) -> Vec<String> {
    notes
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '•']).trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .take(max)
        .map(str::to_owned)
        .collect()
}
