use semver::{Prerelease, Version};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Stable,
    Candidate,
    Beta,
}

impl Channel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Candidate, Self::Beta];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Candidate => "Release candidate",
            Self::Beta => "Beta",
        }
    }

    /// Whether a release on `v`'s channel reaches people following this one.
    pub fn takes(self, v: &Version) -> bool {
        match self {
            Self::Stable => kind(v) == Self::Stable,
            Self::Candidate => kind(v) != Self::Beta,
            Self::Beta => true,
        }
    }
}

pub(super) fn parse(s: &str) -> Option<Version> {
    let v = Version::parse(s).ok()?;
    if !v.build.is_empty() {
        return None;
    }
    if !v.pre.is_empty() {
        let (kind, n) = v.pre.split_once('.')?;
        if !matches!(kind, "rc" | "beta") || n.parse::<u64>().is_err() {
            return None;
        }
    }
    Some(v)
}

pub(super) fn latest(tags: &[Version], channel: Channel) -> Option<&Version> {
    tags.iter().filter(|v| kind(v) == channel).max()
}

fn kind(v: &Version) -> Channel {
    if v.pre.is_empty() {
        Channel::Stable
    } else if v.pre.starts_with("rc.") {
        Channel::Candidate
    } else {
        Channel::Beta
    }
}

fn base(v: &Version) -> Version {
    Version::new(v.major, v.minor, v.patch)
}

pub(super) fn previous(tags: &[Version], target: &Version) -> Option<Version> {
    tags.iter()
        .filter(|v| *v < target && (v.pre.is_empty() || kind(v) == kind(target)))
        .max()
        .cloned()
}

pub(super) fn next(tags: &[Version], choice: &str) -> Result<Version, String> {
    let inc = |n: u64| n.checked_add(1).ok_or("version number overflow");
    let stable = latest(tags, Channel::Stable).cloned().unwrap_or_else(|| Version::new(0, 0, 0));
    let beta = latest(tags, Channel::Beta).filter(|v| **v > stable);
    let rc = latest(tags, Channel::Candidate).filter(|v| **v > stable);
    let v = match choice {
        "major" => Version::new(inc(stable.major)?, 0, 0),
        "minor" => Version::new(stable.major, inc(stable.minor)?, 0),
        "patch" => Version::new(stable.major, stable.minor, inc(stable.patch)?),
        "stable" => base(rc.or(beta).ok_or("no prerelease to promote")?),
        "rc" | "beta" => {
            let active = if choice == "rc" { rc } else { beta };
            let (mut v, n) = if let Some(current) = active {
                let (_, n) = current.pre.split_once('.').ok_or("missing prerelease counter")?;
                (base(current), inc(n.parse().map_err(|_| "invalid counter")?)?)
            } else if let Some(b) = beta {
                (base(b), 1)
            } else {
                let last = rc.unwrap_or(&stable);
                (Version::new(last.major, last.minor, inc(last.patch)?), 1)
            };
            v.pre = Prerelease::new(&format!("{choice}.{n}")).map_err(|e| e.to_string())?;
            v
        }
        s => parse(s.strip_prefix('v').unwrap_or(s)).ok_or(
            "expected patch, minor, major, beta, rc, stable, X.Y.Z, X.Y.Z-beta.N or X.Y.Z-rc.N",
        )?,
    };
    if let Some(existing) = latest(tags, kind(&v)).filter(|other| **other >= v) {
        return Err(format!("v{v} must be newer than v{existing} on that channel"));
    }
    if v <= stable {
        return Err(format!("v{v} must be newer than stable v{stable}"));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_sequences() {
        for (start, choice, expected) in [
            ("0.1.0", "patch", "0.1.1"),
            ("0.1.4", "minor", "0.2.0"),
            ("0.1.4", "major", "1.0.0"),
            ("0.1.0", "beta", "0.1.1-beta.1"),
            ("0.1.1-beta.9", "beta", "0.1.1-beta.10"),
            ("0.1.1-beta.10", "rc", "0.1.1-rc.1"),
            ("0.1.1-rc.1", "rc", "0.1.1-rc.2"),
            ("0.1.1-rc.1", "stable", "0.1.1"),
            ("0.1.1-rc.1", "beta", "0.1.2-beta.1"),
            ("0.1.0", "v0.2.0-beta.1", "0.2.0-beta.1"),
        ] {
            assert_eq!(next(&[parse(start).unwrap()], choice).unwrap().to_string(), expected);
        }
    }

    #[test]
    fn rejects_invalid_releases() {
        let current = parse("0.1.0").unwrap();
        for choice in [
            "0.0.9",
            "0.1.0",
            "stable",
            "0.2.0-alpha.1",
            "0.2.0+build",
            "0.2.0-rc",
            "0.2.0-beta.01",
            "0.2.0-rc.1.2",
        ] {
            assert!(next(std::slice::from_ref(&current), choice).is_err(), "{choice}");
        }
        assert!(next(&[Version::new(u64::MAX, 0, 0)], "major").is_err());
    }

    #[test]
    fn stable_hotfixes_and_both_preview_streams_advance_independently() {
        let tags = ["0.1.0", "0.2.0-beta.3", "0.2.0-rc.1"].map(|v| parse(v).unwrap());
        for (choice, expected) in [
            ("patch", "0.1.1"),
            ("beta", "0.2.0-beta.4"),
            ("rc", "0.2.0-rc.2"),
            ("stable", "0.2.0"),
        ] {
            assert_eq!(next(&tags, choice).unwrap().to_string(), expected);
        }
        assert!(next(&tags, "0.2.0-beta.2").is_err());
        assert_eq!(previous(&tags, &next(&tags, "stable").unwrap()), Some(tags[0].clone()));
    }
}
