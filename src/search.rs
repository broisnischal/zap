//! Query-relevance ranking shared by every backend.
//!
//! Registries return candidate lists in wildly different orders — npm's search,
//! for example, floods keyword-spam packages that merely *tag* the query. Rather
//! than trust each source, backends return raw candidates and the engine ranks
//! them here, so ordering is consistent and name matches always beat tag matches.

use crate::backend::Package;

/// Rank `packages` by relevance to `query`, best first.
///
/// With a non-empty query, packages that don't match anywhere (name, keywords,
/// or description) are dropped. With an empty query, results are ordered purely
/// by popularity so the list is still useful before the user types.
pub fn rank(query: &str, packages: Vec<Package>) -> Vec<Package> {
    let q = query.trim().to_lowercase();

    if q.is_empty() {
        let mut packages = packages;
        packages.sort_by(|a, b| cmp_desc(a.popularity, b.popularity));
        return packages;
    }

    let mut scored: Vec<(f64, Package)> = packages
        .into_iter()
        .filter_map(|p| relevance(&q, &p).map(|s| (s, p)))
        .collect();

    // Stable-ish ordering: score desc, then popularity desc, then name asc.
    scored.sort_by(|a, b| {
        cmp_desc(a.0, b.0)
            .then_with(|| cmp_desc(a.1.popularity, b.1.popularity))
            .then_with(|| a.1.name.len().cmp(&b.1.name.len()))
    });

    scored.into_iter().map(|(_, p)| p).collect()
}

/// Relevance of a single package to an already-lowercased, non-empty `query`.
/// Returns `None` when nothing matches (the package is filtered out).
fn relevance(query: &str, pkg: &Package) -> Option<f64> {
    let name = pkg.name.to_lowercase();
    // Match against the bare name too, so "@scope/foo" competes on "foo".
    let bare = name.rsplit('/').next().unwrap_or(&name);

    let name_score = best(str_score(query, bare), str_score(query, &name));

    let base = match name_score {
        Some(s) => s,
        None => {
            // No name hit — fall back to keyword / description matches, but at a
            // steep discount so they can never outrank an actual name match.
            let kw = pkg
                .extra
                .keywords
                .iter()
                .filter_map(|k| str_score(query, &k.to_lowercase()))
                .fold(0.0_f64, f64::max);
            let desc = pkg
                .description
                .as_deref()
                .and_then(|d| d.to_lowercase().find(query).map(|_| 150.0))
                .unwrap_or(0.0);
            let fallback = kw.max(desc);
            if fallback <= 0.0 {
                return None;
            }
            fallback * 0.05
        }
    };

    // Popularity (0..100) is only a tiebreaker relative to name-match tiers.
    Some(base + pkg.popularity.clamp(0.0, 100.0) * 0.3)
}

/// Score how well `query` matches a single `target` string. Higher is better.
/// Tiers are spaced far apart so a better *kind* of match always wins.
fn str_score(query: &str, target: &str) -> Option<f64> {
    if target == query {
        return Some(1000.0);
    }
    if target.starts_with(query) {
        // Prefix match; prefer targets that are close to the query in length.
        let extra = target.len().saturating_sub(query.len()) as f64;
        return Some(700.0 - extra.min(200.0));
    }
    if let Some(pos) = word_boundary_start(query, target) {
        return Some(500.0 - pos as f64);
    }
    if let Some(pos) = target.find(query) {
        return Some(300.0 - (pos as f64 * 2.0).min(200.0));
    }
    if is_subsequence(query, target) {
        return Some(100.0);
    }
    None
}

/// Position of a word (segment after `-`, `_`, `/`, `.`, space) that `query`
/// prefixes, e.g. "fmt" in "rust-fmt". Lower position = earlier = better.
fn word_boundary_start(query: &str, target: &str) -> Option<usize> {
    let bytes = target.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let at_boundary = i == 0 || matches!(bytes[i - 1], b'-' | b'_' | b'/' | b'.' | b' ');
        if at_boundary && b != b'-' && target[i..].starts_with(query) {
            return Some(i);
        }
    }
    None
}

/// Whether every char of `query` appears in `target` in order (loose fuzzy).
fn is_subsequence(query: &str, target: &str) -> bool {
    let mut q = query.chars().peekable();
    for c in target.chars() {
        match q.peek() {
            Some(&qc) if qc == c => {
                q.next();
            }
            _ => {}
        }
    }
    q.peek().is_none()
}

fn best(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

fn cmp_desc(a: f64, b: f64) -> std::cmp::Ordering {
    b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, pop: f64) -> Package {
        Package::new(name, "1.0.0").with_popularity(pop)
    }

    #[test]
    fn exact_and_prefix_beat_substring_and_spam() {
        let input = vec![
            pkg("@asdf-overlay/electron", 100.0), // substring only
            pkg("asdf-bump", 50.0),               // prefix
            pkg("asdf", 10.0),                    // exact
            {
                let mut p = pkg("lazy-await", 100.0); // keyword spam
                p.extra.keywords = vec!["asdf".into()];
                p
            },
        ];
        let ranked = rank("asdf", input);
        assert_eq!(ranked[0].name, "asdf"); // exact wins despite low popularity
        assert_eq!(ranked[1].name, "asdf-bump"); // prefix next
        assert_eq!(ranked[2].name, "@asdf-overlay/electron"); // substring
        assert_eq!(ranked[3].name, "lazy-await"); // spam last
    }

    #[test]
    fn non_matching_is_filtered() {
        let ranked = rank("react", vec![pkg("vue", 99.0), pkg("react-dom", 1.0)]);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].name, "react-dom");
    }
}
