//! `cargo run --example licenses`, before a version: writes `target/LIBRARIES.txt`, to give with `nunc.exe`. It holds
//! the notices of every library that the program is linked to, read from the libraries themselves.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

const TARGET: &str = "x86_64-pc-windows-msvc";
const NOTICES: [&str; 7] =
    ["license", "licence", "copying", "notice", "copyright", "unlicense", "third-party"];

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let told = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET])
        .current_dir(root)
        .output()?;
    if !told.status.success() {
        bail!("cargo metadata: {}", String::from_utf8_lossy(&told.stderr));
    }
    let told: Value = serde_json::from_slice(&told.stdout)?;
    let linked = linked(&told)?;
    let mut libraries: Vec<&Value> = list(&told["packages"])
        .iter()
        .filter(|it| linked.contains(text(&it["id"])) && !it["source"].is_null())
        .collect();
    libraries.sort_by_key(|it| (text(&it["name"]), text(&it["version"])));

    let mut lines = String::new();
    // The same text is written once, under all those it is for.
    let mut texts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut alone = Vec::new();
    for library in &libraries {
        let name = format!("{} {}", text(&library["name"]), text(&library["version"]));
        let license = library["license"]
            .as_str()
            .with_context(|| format!("{name} does not say its license"))?;
        write!(lines, "{name}: {license}")?;
        if let Some(place) = library["repository"].as_str() {
            write!(lines, ", {place}")?;
        }
        lines.push('\n');
        let folder = Path::new(text(&library["manifest_path"])).parent().context("no folder")?;
        let own = notices(folder)?;
        if own.is_empty() {
            alone.push(format!("{name} ({license})"));
        }
        for notice in own {
            let names = texts.entry(notice).or_default();
            if !names.contains(&name) {
                names.push(name.clone());
            }
        }
    }
    if !alone.is_empty() {
        bail!("No notice in these libraries, look for one: {}", alone.join(", "));
    }

    let mut all = format!(
        "The libraries that Nunc holds, their licenses, and where their source is.\n\n{lines}"
    );
    for (notice, names) in &texts {
        write!(all, "\n{}\n{}\n\n{notice}\n", "=".repeat(80), names.join(", "))?;
    }
    let target = root.join("target");
    std::fs::create_dir_all(&target)?;
    std::fs::write(target.join("LIBRARIES.txt"), all)?;
    println!("target/LIBRARIES.txt: {} libraries, {} notices", libraries.len(), texts.len());
    Ok(())
}

/// What the program is linked to on Windows: neither what builds it, nor what tests it.
fn linked(told: &Value) -> Result<HashSet<&str>> {
    let nodes: HashMap<&str, &Value> =
        list(&told["resolve"]["nodes"]).iter().map(|node| (text(&node["id"]), node)).collect();
    let mut left = vec![told["resolve"]["root"].as_str().context("no root")?];
    let mut seen = HashSet::new();
    while let Some(id) = left.pop() {
        if !seen.insert(id) {
            continue;
        }
        for needed in list(&nodes.get(id).context("unknown library")?["deps"]) {
            if list(&needed["dep_kinds"]).iter().any(|it| it["kind"].is_null()) {
                left.push(text(&needed["pkg"]));
            }
        }
    }
    Ok(seen)
}

/// The texts that a library comes with. Some keep them in a folder.
fn notices(folder: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for path in inside(folder)? {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if !NOTICES.iter().any(|it| name.replace('_', "-").starts_with(it)) {
            continue;
        }
        let files = if path.is_dir() { inside(&path)? } else { vec![path] };
        for file in files.iter().filter(|it| it.is_file()) {
            let bytes = std::fs::read(file)?;
            found.push(String::from_utf8_lossy(&bytes).replace('\r', "").trim().to_string());
        }
    }
    Ok(found)
}

fn inside(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut all =
        std::fs::read_dir(folder)?.map(|it| Ok(it?.path())).collect::<Result<Vec<_>>>()?;
    all.sort();
    Ok(all)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
