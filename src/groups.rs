//! Repository groups for the profiles view, kept in `groups.yml` next to
//! `profiles.yml`. A group names a set of repositories and, optionally, the
//! profile they share. A member set to another profile on its own is an
//! exception: setting the group's profile leaves it alone.

use std::{
    collections::BTreeMap,
    io::{self, Result},
    path::{Path, PathBuf},
};

use serde_yaml_ng::{Mapping, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    /// The profile the group's repositories share; `None` for none.
    pub profile: Option<String>,
    pub repos: Vec<PathBuf>,
    /// Members with a profile of their own (`None`: no profile), kept when
    /// the group's profile is set.
    pub exceptions: BTreeMap<PathBuf, Option<String>>,
    /// The profiles view shows only the group's header row.
    pub collapsed: bool,
}

impl Group {
    pub fn contains(&self, path: &Path) -> bool {
        self.repos.iter().any(|repo| repo == path)
    }

    /// Remember what `path` was set to: an exception when it differs from
    /// the group's profile.
    pub fn record(&mut self, path: &Path, profile: Option<&str>) {
        if profile == self.profile.as_deref() {
            self.exceptions.remove(path);
        } else {
            self.exceptions
                .insert(path.to_owned(), profile.map(str::to_owned));
        }
    }

    pub fn remove(&mut self, path: &Path) {
        self.repos.retain(|repo| repo != path);
        self.exceptions.remove(path);
    }

    /// Members the group's profile applies to: all but the exceptions.
    pub fn followers(&self) -> Vec<PathBuf> {
        self.repos
            .iter()
            .filter(|repo| !self.exceptions.contains_key(*repo))
            .cloned()
            .collect()
    }
}

/// Put `targets` in `groups[group]`, out of every other group; they follow
/// the group's profile from now on, so their exceptions end.
pub fn join(groups: &mut [Group], group: usize, targets: &[PathBuf]) {
    for (index, other) in groups.iter_mut().enumerate() {
        for target in targets {
            if index == group {
                other.exceptions.remove(target);
            } else {
                other.remove(target);
            }
        }
    }
    for target in targets {
        if !groups[group].contains(target) {
            groups[group].repos.push(target.clone());
        }
    }
}

/// `~/…` for a path in the home folder, so the file moves between machines.
fn store(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(relative) => format!("~/{}", relative.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

fn restore(text: &str, home: Option<&Path>) -> PathBuf {
    match (text.strip_prefix("~/"), home) {
        (Some(relative), Some(home)) => home.join(relative),
        _ => PathBuf::from(text),
    }
}

/// Read groups in file order. A missing file holds none.
pub fn load(path: &Path, home: Option<&Path>) -> Result<Vec<Group>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ));
        }
    };
    parse(&text, home).map_err(|error| io::Error::other(format!("{}: {error}", path.display())))
}

fn parse(text: &str, home: Option<&Path>) -> Result<Vec<Group>> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let value: Value = serde_yaml_ng::from_str(text).map_err(|error| invalid(error.to_string()))?;
    if value.is_null() {
        return Ok(Vec::new());
    }
    let mapping = value
        .as_mapping()
        .ok_or_else(|| invalid("expected a mapping of group names".into()))?;
    let mut groups = Vec::new();
    for (name, fields) in mapping {
        let name = name
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid("a group name must be text".into()))?;
        let fields = fields
            .as_mapping()
            .ok_or_else(|| invalid(format!("group {name}: expected its settings")))?;
        let mut group = Group {
            name: name.to_owned(),
            ..Group::default()
        };
        for (key, value) in fields {
            match key.as_str() {
                Some("profile") => {
                    group.profile = match value {
                        Value::Null => None,
                        Value::String(profile) => Some(profile.clone()),
                        _ => return Err(invalid(format!("group {name}: profile must be text"))),
                    };
                }
                Some("collapsed") => {
                    group.collapsed = value.as_bool().ok_or_else(|| {
                        invalid(format!("group {name}: collapsed must be true or false"))
                    })?;
                }
                Some("repos") => {
                    for repo in value.as_sequence().into_iter().flatten() {
                        let repo = repo
                            .as_str()
                            .ok_or_else(|| invalid(format!("group {name}: repos must be paths")))?;
                        group.repos.push(restore(repo, home));
                    }
                }
                Some("exceptions") => {
                    for (repo, profile) in value.as_mapping().into_iter().flatten() {
                        let repo = repo.as_str().ok_or_else(|| {
                            invalid(format!("group {name}: exceptions must be paths"))
                        })?;
                        let profile = match profile {
                            Value::Null => None,
                            Value::String(profile) => Some(profile.clone()),
                            _ => {
                                return Err(invalid(format!(
                                    "group {name}: an exception must name a profile or be null"
                                )));
                            }
                        };
                        group.exceptions.insert(restore(repo, home), profile);
                    }
                }
                _ => {
                    return Err(invalid(format!(
                        "group {name}: unknown setting {}",
                        key.as_str().unwrap_or("?")
                    )));
                }
            }
        }
        groups.push(group);
    }
    Ok(groups)
}

fn render(groups: &[Group], home: Option<&Path>) -> Result<String> {
    let mut mapping = Mapping::new();
    for group in groups {
        let mut fields = Mapping::new();
        if let Some(profile) = &group.profile {
            fields.insert("profile".into(), profile.as_str().into());
        }
        fields.insert(
            "repos".into(),
            Value::Sequence(
                group
                    .repos
                    .iter()
                    .map(|repo| store(repo, home).into())
                    .collect(),
            ),
        );
        if !group.exceptions.is_empty() {
            let mut exceptions = Mapping::new();
            for (repo, profile) in &group.exceptions {
                exceptions.insert(
                    store(repo, home).into(),
                    profile.as_deref().map_or(Value::Null, Value::from),
                );
            }
            fields.insert("exceptions".into(), exceptions.into());
        }
        if group.collapsed {
            fields.insert("collapsed".into(), true.into());
        }
        mapping.insert(group.name.as_str().into(), fields.into());
    }
    let body = serde_yaml_ng::to_string(&mapping).map_err(io::Error::other)?;
    Ok(format!(
        "# yaan repository groups, edited in the profiles view (Alt+P in yaan).\n{body}"
    ))
}

/// Write groups, replacing the file at once so a failed write leaves the
/// old one.
pub fn save(path: &Path, home: Option<&Path>, groups: &[Group]) -> Result<()> {
    let text = render(groups, home)?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    io::Write::write_all(&mut file, text.as_bytes())?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_round_trip_with_home_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let home = Path::new("/home/example");
        let path = dir.path().join("groups.yml");
        assert_eq!(load(&path, Some(home)).unwrap(), []);
        let mut group = Group {
            name: "clients".into(),
            profile: Some("work".into()),
            repos: vec![home.join("code/a"), home.join("code/b"), "/srv/c".into()],
            ..Group::default()
        };
        group.record(&home.join("code/b"), Some("personal"));
        group.record(Path::new("/srv/c"), None);
        group.collapsed = true;
        save(&path, Some(home), std::slice::from_ref(&group)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("- ~/code/a"), "{text}");
        assert!(text.contains("~/code/b: personal"), "{text}");
        assert_eq!(load(&path, Some(home)).unwrap(), [group.clone()]);
        assert_eq!(group.followers(), [home.join("code/a")]);

        // Setting a member back to the group's profile ends its exception.
        group.record(&home.join("code/b"), Some("work"));
        assert_eq!(
            group.followers(),
            [home.join("code/a"), home.join("code/b")]
        );
    }

    #[test]
    fn rejects_group_files_it_would_misread() {
        assert!(parse("- clients\n", None).is_err());
        assert!(parse("clients:\n  repo: [a]\n", None).is_err());
        assert!(parse("clients:\n  exceptions: {a: [x]}\n", None).is_err());
        assert!(parse("clients:\n  collapsed: yes please\n", None).is_err());
        assert_eq!(parse("", None).unwrap(), []);
    }
}
