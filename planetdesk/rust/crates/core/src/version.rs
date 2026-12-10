//! Small semantic-version comparison used by the peer-to-peer updater.
//!
//! The `semver` crate would pull a lot of machinery for the four numbers this
//! project actually ships. Versions are `MAJOR.MINOR.PATCH` with an optional
//! `-prerelease` suffix and `+build` metadata; build metadata never affects
//! ordering and a prerelease sorts before the release (`1.0.0-rc1 < 1.0.0`).

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreIdent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreIdent {
    Numeric(u64),
    Text(String),
}

impl Version {
    /// Parses `v0.1.10`, `0.1.10-beta.2` or `0.1.10+build`. Returns `None`
    /// for anything malformed; callers must never treat `None` as newer.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        let input = input.strip_prefix(['v', 'V']).unwrap_or(input);
        if input.is_empty() {
            return None;
        }
        // Build metadata is ignored for ordering.
        let (input, _build) = match input.split_once('+') {
            Some((left, right)) => (left, Some(right)),
            None => (input, None),
        };
        let (core, pre) = match input.split_once('-') {
            Some((left, right)) => (left, Some(right)),
            None => (input, None),
        };
        if core.is_empty() {
            return None;
        }
        let mut parts = core.split('.');
        let major = parse_number(parts.next()?)?;
        let minor = parse_number(parts.next()?)?;
        let patch = parse_number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some("") => return None,
            Some(text) => text
                .split('.')
                .map(|ident| {
                    if ident.is_empty() {
                        None
                    } else if ident.bytes().all(|b| b.is_ascii_digit()) {
                        parse_number(ident).map(PreIdent::Numeric)
                    } else {
                        Some(PreIdent::Text(ident.to_ascii_lowercase()))
                    }
                })
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn parse_number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| compare_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// An empty prerelease list means the release, which sorts after any rc.
fn compare_pre(a: &[PreIdent], b: &[PreIdent]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    for (left, right) in a.iter().zip(b) {
        let ordering = match (left, right) {
            (PreIdent::Numeric(l), PreIdent::Numeric(r)) => l.cmp(r),
            // Numeric identifiers always sort before alphanumeric ones.
            (PreIdent::Numeric(_), PreIdent::Text(_)) => Ordering::Less,
            (PreIdent::Text(_), PreIdent::Numeric(_)) => Ordering::Greater,
            (PreIdent::Text(l), PreIdent::Text(r)) => l.cmp(r),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    a.len().cmp(&b.len())
}

/// `true` when `candidate` is strictly newer than `current`. Malformed input
/// is never newer, so a bad version can only suppress an update, never cause
/// a downgrade.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// Compares two versions, `None` when either cannot be parsed.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(Version::parse(a)?.cmp(&Version::parse(b)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_components_compare_as_numbers() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.9", "0.1.10"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
    }

    #[test]
    fn prefixes_and_build_metadata_are_ignored() {
        assert_eq!(compare("v0.1.2", "0.1.2"), Some(Ordering::Equal));
        assert_eq!(compare("0.1.2+build.7", "0.1.2"), Some(Ordering::Equal));
    }

    #[test]
    fn prereleases_sort_before_the_release() {
        assert!(is_newer("1.0.0", "1.0.0-rc.1"));
        assert!(is_newer("1.0.0-rc.2", "1.0.0-rc.1"));
        assert!(is_newer("1.0.0-beta", "1.0.0-alpha"));
        assert!(!is_newer("1.0.0-alpha", "1.0.0"));
        assert!(is_newer("1.0.0-alpha.1", "1.0.0-alpha"));
    }

    #[test]
    fn malformed_versions_are_never_newer() {
        assert!(!is_newer("", "0.1.0"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "garbage"));
        assert!(!is_newer("0.1.0.4", "0.1.0"));
        assert_eq!(compare("x.y.z", "0.1.0"), None);
    }
}
