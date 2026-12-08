//! Exclusions: name patterns for files and folders to leave out of folder transfers (and
//! hide from the file lists unless "Show excluded files" is on).
//!
//! A pattern matches one file or folder *name*, ignoring case. `*` and `?` are wildcards; a
//! pattern without them must equal the whole name (`tmp` doesn't match `attempt.txt`).

use crate::model::wildcard_match;

/// The global list a fresh install starts with: harmless system files only. `.git` and
/// `node_modules` are left out because some people deploy them on purpose.
pub const DEFAULT_GLOBAL: [&str; 3] = ["Thumbs.db", "desktop.ini", ".DS_Store"];

/// A compiled exclusion list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Exclusions {
    /// Normalized patterns, lowercased once here so matching doesn't on every call.
    patterns: Vec<String>,
}

impl Exclusions {
    pub fn new(patterns: &[String]) -> Self {
        Self { patterns: normalize(patterns).iter().map(|p| p.to_lowercase()).collect() }
    }

    pub fn is_excluded(&self, name: &str) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let name = name.to_lowercase();
        self.patterns.iter().any(|p| if p.contains('*') || p.contains('?') { wildcard_match(p, &name) } else { *p == name })
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

/// Trim each pattern, drop blanks, and keep the first spelling of duplicates (ignoring case).
pub fn normalize(patterns: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in patterns {
        let p = p.trim();
        if !p.is_empty() && !contains(&out, p) {
            out.push(p.to_string());
        }
    }
    out
}

/// One pattern per line, as typed in an editor.
pub fn parse_lines(text: &str) -> Vec<String> {
    normalize(&text.lines().map(str::to_string).collect::<Vec<_>>())
}

/// What changed between two lists: `(added, removed)`, compared ignoring case.
pub fn diff(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let (old, new) = (normalize(old), normalize(new));
    let added = new.iter().filter(|p| !contains(&old, p)).cloned().collect();
    let removed = old.iter().filter(|p| !contains(&new, p)).cloned().collect();
    (added, removed)
}

/// Apply a global change to a site's list: drop `removed`, append missing `added`, and keep
/// the site's own patterns in their order.
pub fn apply_diff(list: &mut Vec<String>, added: &[String], removed: &[String]) {
    list.retain(|p| !contains(removed, p));
    for a in added {
        if !contains(list, a) {
            list.push(a.clone());
        }
    }
}

fn contains(list: &[String], p: &str) -> bool {
    list.iter().any(|x| x.to_lowercase() == p.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_name_ignoring_case() {
        let ex = Exclusions::new(&["tmp".into(), "Thumbs.db".into()]);
        assert!(ex.is_excluded("tmp") && ex.is_excluded("TMP") && ex.is_excluded("thumbs.DB"));
        assert!(!ex.is_excluded("attempt.txt") && !ex.is_excluded("tmp.txt"));
    }

    #[test]
    fn wildcards() {
        let ex = Exclusions::new(&["*.tmp".into(), "~$*".into(), "file?.log".into()]);
        assert!(ex.is_excluded("a.TMP") && ex.is_excluded("~$Report.docx") && ex.is_excluded("file1.log"));
        assert!(!ex.is_excluded("a.tmp.txt") && !ex.is_excluded("file10.log"));
    }

    #[test]
    fn empty_excludes_nothing() {
        assert!(!Exclusions::default().is_excluded("x"));
        assert!(Exclusions::default().is_empty());
    }

    #[test]
    fn parse_trims_dedupes() {
        assert_eq!(parse_lines(" .git \n\n.GIT\r\nnode_modules\n"), vec![".git".to_string(), "node_modules".into()]);
    }

    #[test]
    fn diff_and_apply_keep_site_extras() {
        let old = vec!["Thumbs.db".to_string(), "*.tmp".into()];
        let new = vec!["Thumbs.db".to_string(), "*.bak".into()];
        let (added, removed) = diff(&old, &new);
        assert_eq!((added.clone(), removed.clone()), (vec!["*.bak".to_string()], vec!["*.tmp".to_string()]));
        let mut site = vec!["Thumbs.db".to_string(), "*.TMP".into(), "uploads".into()];
        apply_diff(&mut site, &added, &removed);
        assert_eq!(site, vec!["Thumbs.db".to_string(), "uploads".into(), "*.bak".into()]);
        apply_diff(&mut site, &added, &removed); // idempotent
        assert_eq!(site.len(), 3);
    }
}
