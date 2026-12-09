//! Checking the Gogs releases list for a newer SWftp.

use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

/// The public releases list (no sign-in needed).
pub const RELEASES_API: &str = "https://git.swtechsolutions.xyz/api/v1/repos/swtech/SWftp/releases";
/// Where "Download page" goes: the newest release is at the top.
pub const RELEASES_PAGE: &str = "https://git.swtechsolutions.xyz/swtech/SWftp/releases";

/// Automatic checks run at most this often.
const CHECK_EVERY_SECS: i64 = 86_400;

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// `v0.4.0` or `0.4.0` as numbers; `None` for anything else (`latest`, `0.5.0-beta`).
pub fn parse_version(s: &str) -> Option<Vec<u64>> {
    let s = s.strip_prefix('v').unwrap_or(s);
    s.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

/// A version for comparing: trailing zeros dropped, so `0.4` and `0.4.0` are equal.
fn comparable(s: &str) -> Option<Vec<u64>> {
    let mut parts = parse_version(s)?;
    while parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

/// One release as the Gogs API lists it (other fields ignored).
#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
}

/// The highest version among published, final releases, without its `v`.
pub fn newest_version(releases: &[Release]) -> Option<String> {
    releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| comparable(&r.tag_name).map(|v| (v, r.tag_name.strip_prefix('v').unwrap_or(&r.tag_name).to_string())))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name)| name)
}

/// Whether `candidate` is a higher version than `current` (false if either doesn't parse).
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((comparable(candidate), comparable(current)), (Some(a), Some(b)) if a > b)
}

/// Whether an automatic check is due, given when the last one ran (Unix seconds, 0 = never).
/// A last check in the future (the clock went back) counts as due.
pub fn check_due(last: i64, now: i64) -> bool {
    last == 0 || last > now || now - last > CHECK_EVERY_SECS
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Show the bar for this version.
    Show(String),
    /// Say "You're up to date" (manual checks only).
    UpToDate,
    /// Say the check failed (manual checks only).
    Failed(String),
    Nothing,
}

/// What to show for a check's result. Automatic checks stay quiet unless there is a newer
/// version the user hasn't skipped; a manual check always answers.
pub fn outcome(result: Result<Option<String>, String>, current: &str, skipped: &str, manual: bool) -> Outcome {
    match result {
        Ok(Some(v)) if is_newer(&v, current) => {
            if !manual && v == skipped {
                Outcome::Nothing
            } else {
                Outcome::Show(v)
            }
        }
        Ok(_) if manual => Outcome::UpToDate,
        Err(e) if manual => Outcome::Failed(e),
        _ => Outcome::Nothing,
    }
}

/// The bar to show at startup for an update found by an earlier check, unless it has been
/// installed or skipped since.
pub fn startup_bar(seen: &str, current: &str, skipped: &str) -> Option<String> {
    (is_newer(seen, current) && seen != skipped).then(|| seen.to_string())
}

/// Remembers a check's result: a successful one sets the check time and the newer version
/// found (empty when there is none); a failed one changes nothing, so the next start retries.
pub fn after_check(last_check: &mut i64, seen: &mut String, result: &Result<Option<String>, String>, current: &str, now: i64) {
    if let Ok(newest) = result {
        *last_check = now;
        *seen = newest.clone().filter(|v| is_newer(v, current)).unwrap_or_default();
    }
}
/// Fetches the releases list and returns the newest final version (`None` if none parses).
pub async fn fetch_newest(proxy: Option<crate::remote::proxy::ProxyConfig>) -> Result<Option<String>> {
    let mut client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(format!("SWftp/{}", current_version()));
    if let Some(p) = proxy {
        client = client.proxy(p.reqwest()?);
    }
    let body = client
        .build()?
        .get(RELEASES_API)
        .send()
        .await
        .context("Could not reach the releases page")?
        .error_for_status()?
        .text()
        .await?;
    let releases: Vec<Release> = serde_json::from_str(&body).context("The releases list could not be read")?;
    Ok(newest_version(&releases))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_rules() {
        assert_eq!(parse_version("v0.4.0"), Some(vec![0, 4, 0]));
        assert_eq!(parse_version("0.10.2"), Some(vec![0, 10, 2]));
        assert_eq!(parse_version("v0.5.0-beta"), None);
        assert_eq!(parse_version("latest"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("v"), None);
        assert!(is_newer("0.10.0", "0.9.2"));
        assert!(!is_newer("0.4", "0.4.0"));
        assert!(!is_newer("0.4.0", "0.4.0"));
        assert!(!is_newer("junk", "0.4.0"));
    }

    #[test]
    fn newest_version_picks_highest_parseable() {
        let json = r#"[
            {"id":1,"tag_name":"v0.9.2","draft":false,"prerelease":false,"body":"x"},
            {"id":2,"tag_name":"v0.10.0","draft":false,"prerelease":false},
            {"id":3,"tag_name":"v0.11.0","draft":true,"prerelease":false},
            {"id":4,"tag_name":"v0.12.0","draft":false,"prerelease":true},
            {"id":5,"tag_name":"latest","draft":false,"prerelease":false},
            {"id":6,"tag_name":"v0.5.0-beta","draft":false,"prerelease":false}
        ]"#;
        let r: Vec<Release> = serde_json::from_str(json).unwrap();
        assert_eq!(newest_version(&r).as_deref(), Some("0.10.0"));
        assert_eq!(newest_version(&[]), None);
    }

    #[test]
    fn check_due_rules() {
        let day = 86_400;
        assert!(check_due(0, 1_000_000));
        assert!(!check_due(1_000_000, 1_000_000 + day));
        assert!(check_due(1_000_000, 1_000_000 + day + 1));
        // Clock moved backwards: check rather than never again.
        assert!(check_due(1_000_000 + day * 10, 1_000_000));
    }

    #[test]
    fn outcome_rules() {
        let ok = |v: &str| Ok(Some(v.to_string()));
        assert_eq!(outcome(ok("0.5.0"), "0.4.0", "", false), Outcome::Show("0.5.0".into()));
        assert_eq!(outcome(ok("0.5.0"), "0.4.0", "0.5.0", false), Outcome::Nothing);
        assert_eq!(outcome(ok("0.5.0"), "0.4.0", "0.5.0", true), Outcome::Show("0.5.0".into()));
        assert_eq!(outcome(ok("0.6.0"), "0.4.0", "0.5.0", false), Outcome::Show("0.6.0".into()));
        // A local build newer than any release.
        assert_eq!(outcome(ok("0.4.0"), "0.4.1", "", false), Outcome::Nothing);
        assert_eq!(outcome(ok("0.4.0"), "0.4.1", "", true), Outcome::UpToDate);
        assert_eq!(outcome(Ok(None), "0.4.0", "", true), Outcome::UpToDate);
        // Offline: silent unless asked.
        assert_eq!(outcome(Err("offline".into()), "0.4.0", "", false), Outcome::Nothing);
        assert_eq!(outcome(Err("offline".into()), "0.4.0", "", true), Outcome::Failed("offline".into()));
    }

    #[test]
    fn a_found_update_shows_again_at_the_next_start() {
        // Found earlier and not skipped: the bar comes back without waiting a day.
        assert_eq!(startup_bar("0.5.0", "0.4.0", ""), Some("0.5.0".to_string()));
        assert_eq!(startup_bar("0.5.0", "0.4.0", "0.5.0"), None);
        // Installed since: nothing to show.
        assert_eq!(startup_bar("0.5.0", "0.5.0", ""), None);
        assert_eq!(startup_bar("", "0.4.0", ""), None);
    }

    #[test]
    fn only_a_successful_check_is_remembered() {
        let (mut last, mut seen) = (100, String::new());
        after_check(&mut last, &mut seen, &Ok(Some("0.5.0".into())), "0.4.0", 5_000);
        assert_eq!((last, seen.as_str()), (5_000, "0.5.0"));
        // Offline: the next start tries again, and the known update stays.
        after_check(&mut last, &mut seen, &Err("offline".into()), "0.4.0", 9_000);
        assert_eq!((last, seen.as_str()), (5_000, "0.5.0"));
        // Up to date (or the release was withdrawn): forgotten.
        after_check(&mut last, &mut seen, &Ok(Some("0.4.0".into())), "0.4.0", 9_000);
        assert_eq!((last, seen.as_str()), (9_000, ""));
    }
    /// Reads the real releases list: `cargo test --lib fetch_newest_live -- --ignored`.
    #[test]
    #[ignore]
    fn fetch_newest_live() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let v = rt.block_on(fetch_newest(None)).unwrap().expect("a release");
        assert!(parse_version(&v).is_some(), "{v}");
    }
    #[test]
    fn settings_default_to_checking() {
        let s: crate::config::Settings = serde_json::from_str("{}").unwrap();
        assert!(s.check_updates);
        assert_eq!(s.last_update_check, 0);
        assert_eq!(s.skipped_version, "");
        assert!(crate::config::Settings::default().check_updates);
    }
}
