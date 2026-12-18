//! Read skill metadata for discovery. Only the body of an explicitly selected
//! skill is sent with a task. Discovery never executes project code.
use anyhow::Result;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
const MAX_BYTES: usize = 128 * 1024;

pub struct Skill {
    pub body: String,
    pub description: String,
    pub path: PathBuf,
    pub project: bool,
}

fn parse(path: PathBuf, project: bool) -> Option<(String, Skill)> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
        return None;
    }
    let mut raw = String::new();
    fs::File::open(&path)
        .ok()?
        .take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() > MAX_BYTES {
        return None;
    }
    let raw = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (name, description, body) = if let Some(rest) = raw.strip_prefix("---\n") {
        let (header, body) = rest.split_once("\n---\n")?;
        let data: serde_json::Value = serde_yaml_ng::from_str(header).ok()?;
        let name = data["name"].as_str()?.trim().to_string();
        let description = data["description"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (name, description.chars().take(320).collect(), body)
    } else {
        (
            path.parent()?.file_name()?.to_str()?.to_owned(),
            String::new(),
            raw.as_str(),
        )
    };
    if name.trim().is_empty()
        || name.len() > 128
        || name.chars().any(char::is_control)
        || body.trim().is_empty()
    {
        return None;
    }
    Some((
        name,
        Skill {
            body: body.trim().into(),
            description,
            path,
            project,
        },
    ))
}

pub fn skills(
    home: &Path,
    cwd: &Path,
    trusted: bool,
    allowed: impl Fn(&Path) -> bool,
) -> Result<BTreeMap<String, Skill>> {
    let mut list = BTreeMap::new();
    for (root, project) in [
        (home.join("skills"), false),
        (cwd.join(".fixocli/skills"), true),
    ] {
        if project && (!trusted || cwd.join(".fixocli").is_symlink()) {
            continue;
        }
        if !root.is_dir() || root.is_symlink() {
            continue;
        }
        let mut folders = fs::read_dir(&root)?
            .take(512)
            .flatten()
            .filter(|item| item.file_type().is_ok_and(|f| f.is_dir()))
            .map(|item| item.path())
            .collect::<Vec<_>>();
        folders.sort();
        for folder in folders {
            let path = folder.join("SKILL.md");
            if project && !allowed(path.strip_prefix(cwd)?) {
                continue;
            }
            if let Some((id, skill)) = parse(path, project) {
                list.insert(id, skill);
            }
        }
    }
    Ok(list)
}
