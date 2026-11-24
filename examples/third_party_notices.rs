//! Writes THIRD-PARTY-NOTICES.txt: every crate compiled into swftp.exe, its license, and the
//! license / notice files it ships with (needed to redistribute the binary).
//!
//!   cargo run --example third_party_notices -- THIRD-PARTY-NOTICES.txt
//!
//! Only normal (runtime) dependencies for the current target are listed: build scripts,
//! proc-macro helpers and test-only crates are not part of the shipped program.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "THIRD-PARTY-NOTICES.txt".into());
    let target = host_target();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let meta = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", &target])
        .output()
        .expect("run cargo metadata");
    assert!(meta.status.success(), "cargo metadata failed: {}", String::from_utf8_lossy(&meta.stderr));
    let meta: Value = serde_json::from_slice(&meta.stdout).expect("parse cargo metadata");

    let packages: HashMap<&str, &Value> = meta["packages"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p)).collect();
    let nodes: HashMap<&str, &Value> = meta["resolve"]["nodes"].as_array().unwrap().iter().map(|n| (n["id"].as_str().unwrap(), n)).collect();
    let root = meta["resolve"]["root"].as_str().expect("root package");

    // Walk runtime dependencies only; proc-macros run at compile time and aren't shipped.
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for dep in nodes[id]["deps"].as_array().unwrap() {
            let runtime = dep["dep_kinds"].as_array().unwrap().iter().any(|k| k["kind"].is_null());
            let dep_id = dep["pkg"].as_str().unwrap();
            let proc_macro = packages[dep_id]["targets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["kind"].as_array().unwrap().iter().any(|k| k == "proc-macro"));
            if runtime && !proc_macro {
                stack.push(dep_id);
            }
        }
    }
    seen.remove(root);

    let mut crates: Vec<&Value> = seen.iter().map(|id| packages[id]).collect();
    crates.sort_by_key(|p| (p["name"].as_str().unwrap().to_lowercase(), p["version"].as_str().unwrap().to_string()));

    let mut s = String::new();
    writeln!(s, "SWftp - third-party software notices").unwrap();
    writeln!(s, "====================================\n").unwrap();
    writeln!(s, "SWftp is licensed under the GNU General Public License, version 3 or later (see LICENSE).").unwrap();
    writeln!(s, "It includes the following open-source components, each under its own license. Where a").unwrap();
    writeln!(s, "component offers a choice of licenses, it is used under any one of them that is compatible").unwrap();
    writeln!(s, "with the GPL. The license and notice files shipped with each component follow the list.\n").unwrap();

    // ---- summary
    let mut by_license: BTreeMap<String, usize> = BTreeMap::new();
    for p in &crates {
        *by_license.entry(license_of(p)).or_default() += 1;
    }
    writeln!(s, "{} components:\n", crates.len()).unwrap();
    for p in &crates {
        let repo = p["repository"].as_str().unwrap_or("");
        writeln!(s, "  {} {}  [{}]  {}", p["name"].as_str().unwrap(), p["version"].as_str().unwrap(), license_of(p), repo).unwrap();
    }

    // ---- full texts, identical files printed once
    writeln!(s, "\n\nLicense and notice texts").unwrap();
    writeln!(s, "========================").unwrap();
    let mut texts: Vec<(String, Vec<String>)> = Vec::new(); // text -> crates using it
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut without_files = Vec::new();
    for p in &crates {
        let label = format!("{} {}", p["name"].as_str().unwrap(), p["version"].as_str().unwrap());
        let files = license_files(p);
        if files.is_empty() {
            let authors: Vec<&str> = p["authors"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            let by = if authors.is_empty() { String::new() } else { format!("; copyright {}", authors.join(", ")) };
            without_files.push((format!("{label} ({}{by})", license_of(p)), license_of(p)));
        }
        for text in files {
            let key = normalize(&text);
            match index.get(&key) {
                Some(&i) => texts[i].1.push(label.clone()),
                None => {
                    index.insert(key, texts.len());
                    texts.push((text, vec![label.clone()]));
                }
            }
        }
    }
    for (text, users) in &texts {
        writeln!(s, "\n{}", "-".repeat(78)).unwrap();
        writeln!(s, "Used by: {}", users.join(", ")).unwrap();
        writeln!(s, "{}\n", "-".repeat(78)).unwrap();
        writeln!(s, "{}", text.trim_end()).unwrap();
    }
    if !without_files.is_empty() {
        writeln!(s, "\n{}", "-".repeat(78)).unwrap();
        writeln!(s, "These components ship no license file of their own. They are used under the standard").unwrap();
        writeln!(s, "license texts that follow (from https://spdx.org/licenses/):\n").unwrap();
        for (c, _) in &without_files {
            writeln!(s, "  {c}").unwrap();
        }
        // One standard text per license these crates need: for "A OR B" the first one we have,
        // for "A AND B" all of them.
        let std_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("installer").join("licenses");
        let mut needed: Vec<String> = Vec::new();
        for (_, lic) in &without_files {
            let all = lic.contains(" AND ");
            let ids = lic.split(|c: char| c == '(' || c == ')' || c.is_whitespace()).filter(|t| !t.is_empty() && *t != "OR" && *t != "AND");
            for id in ids {
                if std_dir.join(format!("{id}.txt")).is_file() {
                    if !needed.iter().any(|n| n == id) {
                        needed.push(id.to_string());
                    }
                    if !all {
                        break;
                    }
                }
            }
        }
        needed.sort();
        for id in needed {
            let text = std::fs::read_to_string(std_dir.join(format!("{id}.txt"))).expect("read standard license text");
            writeln!(s, "\n{}", "-".repeat(78)).unwrap();
            writeln!(s, "Standard text: {id}").unwrap();
            writeln!(s, "{}\n", "-".repeat(78)).unwrap();
            writeln!(s, "{}", text.trim_end()).unwrap();
        }
    }

    std::fs::write(&out, s.replace("\r\n", "\n")).expect("write notices");
    println!("wrote {out}: {} components, {} distinct license texts", crates.len(), texts.len());
}

fn host_target() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc).arg("-vV").output().expect("run rustc -vV");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
        .expect("host target")
}

fn license_of(p: &Value) -> String {
    p["license"].as_str().map(|l| l.replace('/', " OR ")).unwrap_or_else(|| "see license file".into())
}

/// LICENSE*, LICENCE*, COPYING*, NOTICE* and COPYRIGHT* files at the top of the crate.
fn license_files(p: &Value) -> Vec<String> {
    let dir = Path::new(p["manifest_path"].as_str().unwrap()).parent().unwrap().to_path_buf();
    let mut found: Vec<_> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_uppercase();
            ["LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"].iter().any(|k| n.starts_with(k))
        })
        .map(|e| e.path())
        .collect();
    // bundled assets (e.g. fonts) often carry their licenses in a subfolder
    for sub in ["fonts", "licenses", "LICENSES"] {
        if let Ok(rd) = std::fs::read_dir(dir.join(sub)) {
            found.extend(rd.flatten().map(|e| e.path()).filter(|f| f.is_file() && f.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt"))));
        }
    }
    // a crate may point at a license file elsewhere in the package
    if let Some(f) = p["license_file"].as_str() {
        let path = dir.join(f);
        if path.is_file() && !found.contains(&path) {
            found.push(path);
        }
    }
    found.sort();
    found.into_iter().filter_map(|f| std::fs::read_to_string(f).ok()).filter(|t| !t.trim().is_empty()).collect()
}

fn normalize(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}
