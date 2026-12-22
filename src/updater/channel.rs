//! Shared with `cargo x release`, so its channel preview matches the app.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Channel {
    #[default]
    Stable,
    Candidate,
    Beta,
}

impl Channel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Candidate, Self::Beta];

    /// The name stored in the settings.
    pub fn id(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Candidate => "rc",
            Self::Beta => "beta",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|channel| channel.id() == id).unwrap_or_default()
    }

    /// The channel a version is released on, or `None` for other prereleases.
    pub fn of(version: &str) -> Option<Self> {
        let version = version.trim().trim_start_matches(['v', 'V']);
        let version = version.split('+').next().unwrap_or_default();
        let Some((_, pre)) = version.split_once('-') else {
            return Some(Self::Stable);
        };
        match pre.split('.').next() {
            Some("rc") => Some(Self::Candidate),
            Some("beta") => Some(Self::Beta),
            _ => None,
        }
    }

    /// Whether people following this channel are offered `version`.
    pub fn takes(self, version: &str) -> bool {
        Self::of(version).is_some_and(|channel| channel <= self)
    }
}
