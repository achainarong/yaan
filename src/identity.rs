//! Git identity profiles: a name, email, SSH key and signing key kept in
//! yaan's `profiles.yml`, applied to a repository as its local Git
//! configuration (`.git/config`, never committed). Repositories are read and
//! written with the `git config` program.

use std::{
    io::{self, Result},
    path::{Path, PathBuf},
};

/// A profile from `profiles.yml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub user_name: Option<String>,
    pub email: Option<String>,
    /// A private key file; becomes `core.sshCommand`.
    pub ssh_key: Option<String>,
    /// A complete `core.sshCommand`, used instead of one built from
    /// `ssh_key`.
    pub ssh_command: Option<String>,
    pub signing_key: Option<String>,
}

/// The local settings a profile manages; applying a profile sets or unsets
/// every one of them, so switching profiles leaves nothing of the old one.
const MANAGED: [&str; 5] = [
    "user.name",
    "user.email",
    "user.signingkey",
    "core.sshcommand",
    "yaan.profile",
];

impl Profile {
    /// Whether the profile sets anything.
    pub fn is_empty(&self) -> bool {
        self.user_name.is_none()
            && self.email.is_none()
            && self.ssh_key.is_none()
            && self.ssh_command.is_none()
            && self.signing_key.is_none()
    }

    /// The fields in file order, by their key in `profiles.yml`.
    fn fields(&self) -> [(&'static str, &Option<String>); 5] {
        [
            ("name", &self.user_name),
            ("email", &self.email),
            ("sshKey", &self.ssh_key),
            ("signingKey", &self.signing_key),
            ("sshCommand", &self.ssh_command),
        ]
    }

    /// Set one field by its key in `profiles.yml`; false for an unknown key.
    pub fn set(&mut self, field: &str, value: &str) -> bool {
        let value = Some(value.trim().to_owned()).filter(|value| !value.is_empty());
        let slot = match field {
            "name" => &mut self.user_name,
            "email" => &mut self.email,
            "sshKey" => &mut self.ssh_key,
            "sshCommand" => &mut self.ssh_command,
            "signingKey" => &mut self.signing_key,
            _ => return false,
        };
        *slot = value;
        true
    }

    /// Whether the SSH key file is missing; `None` without a key.
    pub fn missing_key(&self) -> Option<PathBuf> {
        let key = self.ssh_key.as_ref()?;
        let path = expand_home(key, home().as_deref()).ok()?;
        (!path.is_file()).then_some(path)
    }

    /// The `core.sshCommand` this profile sets. A key file must exist; `~`
    /// is expanded here because the path is quoted for the shell.
    pub fn ssh_command(&self, home: Option<&Path>) -> Result<Option<String>> {
        if self.ssh_command.is_none()
            && let Some(key) = &self.ssh_key
            && let path = expand_home(key, home)?
            && !path.is_file()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Profile {}: SSH key {} does not exist",
                    self.name,
                    path.display()
                ),
            ));
        }
        self.planned_ssh_command(home)
    }

    /// The `core.sshCommand` without checking the key file, to compare
    /// with what a repository has (on every frame, so without disk access).
    fn planned_ssh_command(&self, home: Option<&Path>) -> Result<Option<String>> {
        if let Some(command) = &self.ssh_command {
            return Ok(Some(command.clone()));
        }
        let Some(key) = &self.ssh_key else {
            return Ok(None);
        };
        let path = expand_home(key, home)?;
        Ok(Some(format!(
            "ssh -i {} -o IdentitiesOnly=yes",
            shell_words::quote(&path.to_string_lossy())
        )))
    }

    /// Every managed key with the value to set, or `None` to unset it.
    fn settings(&self, ssh_command: Option<String>) -> [(&'static str, Option<String>); 5] {
        [
            ("user.name", self.user_name.clone()),
            ("user.email", self.email.clone()),
            ("user.signingkey", self.signing_key.clone()),
            ("core.sshcommand", ssh_command),
            ("yaan.profile", Some(self.name.clone())),
        ]
    }
}

fn expand_home(path: &str, home: Option<&Path>) -> Result<PathBuf> {
    let rest = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => return Ok(PathBuf::from(path)),
    };
    let home = home.ok_or_else(|| io::Error::other("HOME is unset; cannot expand ~"))?;
    Ok(home.join(rest))
}

/// Read profiles in file order. A missing file holds none.
pub fn load_profiles(path: &Path) -> Result<Vec<Profile>> {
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
    parse_profiles(&text).map_err(|error| io::Error::other(format!("{}: {error}", path.display())))
}

fn parse_profiles(text: &str) -> Result<Vec<Profile>> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|error| invalid(error.to_string()))?;
    if value.is_null() {
        return Ok(Vec::new());
    }
    let mapping = value
        .as_mapping()
        .ok_or_else(|| invalid("expected a mapping of profile names".into()))?;
    let mut profiles = Vec::new();
    for (name, fields) in mapping {
        let name = name
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid("a profile name must be text".into()))?;
        let mut profile = Profile {
            name: name.to_owned(),
            ..Profile::default()
        };
        let fields = fields
            .as_mapping()
            .ok_or_else(|| invalid(format!("profile {name}: expected its settings")))?;
        for (field, value) in fields {
            let (Some(field), Some(value)) = (field.as_str(), value.as_str()) else {
                return Err(invalid(format!("profile {name}: settings must be text")));
            };
            if !profile.set(field, value) {
                return Err(invalid(format!("profile {name}: unknown setting {field}")));
            }
        }
        profiles.push(profile);
    }
    Ok(profiles)
}

fn render_profiles(profiles: &[Profile]) -> Result<String> {
    let mut mapping = serde_yaml_ng::Mapping::new();
    for profile in profiles {
        let mut fields = serde_yaml_ng::Mapping::new();
        for (key, value) in profile.fields() {
            if let Some(value) = value {
                fields.insert(key.into(), value.as_str().into());
            }
        }
        mapping.insert(profile.name.as_str().into(), fields.into());
    }
    let body = serde_yaml_ng::to_string(&mapping).map_err(io::Error::other)?;
    Ok(format!(
        "# yaan identity profiles, edited in the profiles view (Alt+P in yaan).\n{body}"
    ))
}

/// Write profiles, replacing the file at once so a failed write leaves the
/// old one.
pub fn save_profiles(path: &Path, profiles: &[Profile]) -> Result<()> {
    let text = render_profiles(profiles)?;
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

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// One setting as Git resolves it, and the level it came from: `local`,
/// `global`, `system`, `worktree` or `command`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Setting {
    pub value: String,
    pub scope: String,
}

/// The identity Git uses in a repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub name: Option<Setting>,
    pub email: Option<Setting>,
    pub signing_key: Option<Setting>,
    pub ssh_command: Option<Setting>,
    /// The profile yaan last applied (`yaan.profile` in the local config).
    pub profile: Option<String>,
}

/// How an identity relates to the configured profiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Match {
    /// No profile was applied.
    None,
    /// The named profile is applied and still in effect.
    Profile(String),
    /// The named profile was applied, but a setting differs from it now
    /// (edited by hand, or the profile changed in the config).
    Changed(String),
    /// The applied profile is no longer in the config.
    Unknown(String),
}

impl Identity {
    /// Parse `git config --show-scope -z --get-regexp` output: entries of
    /// `scope NUL key LF value NUL`. Later entries win, as in Git.
    pub fn parse(output: &[u8]) -> Self {
        let mut identity = Self::default();
        let mut fields = output.split(|&byte| byte == 0);
        while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
            let setting = Setting {
                value: value.to_owned(),
                scope: String::from_utf8_lossy(scope).into_owned(),
            };
            match key.to_ascii_lowercase().as_str() {
                "user.name" => identity.name = Some(setting),
                "user.email" => identity.email = Some(setting),
                "user.signingkey" => identity.signing_key = Some(setting),
                "core.sshcommand" => identity.ssh_command = Some(setting),
                "yaan.profile" if setting.scope == "local" => {
                    identity.profile = Some(setting.value);
                }
                _ => {}
            }
        }
        identity
    }

    pub fn matching(&self, profiles: &[Profile]) -> Match {
        let Some(name) = &self.profile else {
            return Match::None;
        };
        let Some(profile) = profiles.iter().find(|profile| profile.name == *name) else {
            return Match::Unknown(name.clone());
        };
        let Ok(ssh_command) = profile.planned_ssh_command(home().as_deref()) else {
            return Match::Changed(name.clone());
        };
        let settings = profile.settings(ssh_command);
        let current = |key: &str| {
            match key {
                "user.name" => &self.name,
                "user.email" => &self.email,
                "user.signingkey" => &self.signing_key,
                _ => &self.ssh_command,
            }
            .as_ref()
            .filter(|setting| setting.scope == "local")
            .map(|setting| setting.value.as_str())
        };
        let same = settings
            .iter()
            .filter(|(key, _)| *key != "yaan.profile")
            .all(|(key, value)| current(key) == value.as_deref());
        if same {
            Match::Profile(name.clone())
        } else {
            Match::Changed(name.clone())
        }
    }

    /// A short label for the SSH command: the key file it passes with
    /// `-i`, `custom` for any other command, or `default`.
    pub fn ssh_label(&self) -> String {
        let Some(setting) = &self.ssh_command else {
            return "default".into();
        };
        let words = shell_words::split(&setting.value).unwrap_or_default();
        words
            .iter()
            .position(|word| word == "-i")
            .and_then(|index| words.get(index + 1))
            .map(|key| {
                Path::new(key)
                    .file_name()
                    .map_or_else(|| key.clone(), |name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "custom".into())
    }
}

/// Read the identity Git uses in `path`, includes and every level counted.
pub fn read(path: &Path) -> Result<Identity> {
    let pattern = format!("^({})$", MANAGED.join("|").replace('.', "\\."));
    let output = crate::git::command(path)
        .args(["config", "--show-scope", "-z", "--get-regexp", &pattern])
        .output()?;
    // Exit 1: none of the keys is set anywhere.
    if output.status.code() == Some(1) {
        return Ok(Identity::default());
    }
    Ok(Identity::parse(&crate::git::checked(output)?))
}

/// Write `profile` to the repository's local config, unsetting the managed
/// keys it leaves empty.
pub fn apply(path: &Path, profile: &Profile) -> Result<()> {
    if profile.is_empty() {
        return Err(io::Error::other(format!(
            "Profile {} sets nothing",
            profile.name
        )));
    }
    // Resolved before any write, so a missing key file changes nothing.
    let settings = profile.settings(profile.ssh_command(home().as_deref())?);
    for (key, value) in settings {
        match value {
            Some(value) => {
                crate::git::output(path, ["config", "--local", key, &value])?;
            }
            None => unset(path, key)?,
        }
    }
    Ok(())
}

/// Remove every managed key from the repository's local config, so the
/// global identity applies again.
pub fn clear(path: &Path) -> Result<()> {
    for key in MANAGED {
        unset(path, key)?;
    }
    Ok(())
}

fn unset(path: &Path, key: &str) -> Result<()> {
    let output = crate::git::command(path)
        .args(["config", "--local", "--unset-all", key])
        .output()?;
    // Exit 5: the key was not set.
    if output.status.code() == Some(5) {
        return Ok(());
    }
    crate::git::checked(output).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        dir
    }

    fn profile(name: &str, email: &str) -> Profile {
        Profile {
            name: name.into(),
            user_name: Some("Example User".into()),
            email: Some(email.into()),
            ..Profile::default()
        }
    }

    #[test]
    fn parses_scoped_settings_and_later_levels_win() {
        let output = b"global\0user.email\nglobal@example.com\0local\0user.email\nlocal@example.com\0local\0core.sshcommand\nssh -i '/keys/id example' -o IdentitiesOnly=yes\0local\0yaan.profile\nwork\0";
        let identity = Identity::parse(output);
        assert_eq!(
            identity.email,
            Some(Setting {
                value: "local@example.com".into(),
                scope: "local".into()
            })
        );
        assert_eq!(identity.profile.as_deref(), Some("work"));
        assert_eq!(identity.ssh_label(), "id example");
        assert_eq!(Identity::default().ssh_label(), "default");
    }

    #[test]
    fn a_profile_marker_outside_the_local_config_is_ignored() {
        let identity = Identity::parse(b"global\0yaan.profile\nwork\0");
        assert_eq!(identity.profile, None);
    }

    #[test]
    fn builds_the_ssh_command_from_an_existing_key_only() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".ssh/id_example"), "").unwrap();
        let mut profile = profile("work", "work@example.com");
        profile.ssh_key = Some("~/.ssh/id_example".into());
        let command = profile.ssh_command(Some(home.path())).unwrap().unwrap();
        let expected = home.path().join(".ssh/id_example");
        assert_eq!(
            shell_words::split(&command).unwrap(),
            [
                "ssh",
                "-i",
                &expected.to_string_lossy(),
                "-o",
                "IdentitiesOnly=yes"
            ]
        );
        profile.ssh_key = Some("~/.ssh/missing".into());
        assert_eq!(
            profile.ssh_command(Some(home.path())).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        profile.ssh_command = Some("ssh -F /dev/null".into());
        assert_eq!(
            profile.ssh_command(Some(home.path())).unwrap().as_deref(),
            Some("ssh -F /dev/null")
        );
    }

    #[test]
    fn applies_switches_and_clears_profiles_in_the_local_config() {
        let repo = repository();
        let path = repo.path();
        let mut work = profile("work", "work@example.com");
        work.signing_key = Some("ABC123".into());
        let personal = profile("personal", "personal@example.com");
        let profiles = [work.clone(), personal.clone()];

        apply(path, &work).unwrap();
        let identity = read(path).unwrap();
        assert_eq!(identity.matching(&profiles), Match::Profile("work".into()));
        assert_eq!(identity.signing_key.unwrap().value, "ABC123");

        // Switching removes what the new profile leaves out.
        apply(path, &personal).unwrap();
        let identity = read(path).unwrap();
        assert_eq!(
            identity.matching(&profiles),
            Match::Profile("personal".into())
        );
        assert_eq!(
            identity.email.as_ref().unwrap().value,
            "personal@example.com"
        );
        assert!(
            identity
                .signing_key
                .as_ref()
                .is_none_or(|key| key.scope != "local")
        );

        crate::git::output(
            path,
            ["config", "--local", "user.email", "edited@example.com"],
        )
        .unwrap();
        assert_eq!(
            read(path).unwrap().matching(&profiles),
            Match::Changed("personal".into())
        );
        assert_eq!(
            read(path).unwrap().matching(&profiles[..1]),
            Match::Unknown("personal".into())
        );

        clear(path).unwrap();
        let identity = read(path).unwrap();
        assert_eq!(identity.matching(&profiles), Match::None);
        assert!(
            identity
                .email
                .as_ref()
                .is_none_or(|email| email.scope != "local")
        );
    }

    #[test]
    fn profiles_round_trip_through_their_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/profiles.yml");
        assert_eq!(load_profiles(&path).unwrap(), []);
        let mut work = profile("work", "work@example.com");
        work.ssh_key = Some("~/.ssh/id_work".into());
        let profiles = vec![work, profile("personal", "personal@example.com")];
        save_profiles(&path, &profiles).unwrap();
        assert_eq!(load_profiles(&path).unwrap(), profiles);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("sshKey: ~/.ssh/id_work")
        );
    }

    #[test]
    fn rejects_profile_files_it_would_misread() {
        assert!(parse_profiles("- work\n").is_err());
        assert!(parse_profiles("work:\n  emial: x@example.com\n").is_err());
        assert!(parse_profiles("work: x\n").is_err());
        assert_eq!(parse_profiles("").unwrap(), []);
    }

    #[test]
    fn a_missing_key_file_changes_nothing() {
        let repo = repository();
        let mut broken = profile("broken", "broken@example.com");
        broken.ssh_key = Some("/nonexistent/id_example".into());
        assert!(apply(repo.path(), &broken).is_err());
        assert_eq!(read(repo.path()).unwrap().profile, None);
    }
}
