//! The workspace's `a`: put the listed repositories in a repository group
//! (an existing one or a new one) without leaving the workspace. A group
//! with a profile sets it in them on another thread.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, List, ListItem, Paragraph},
};

use crate::{
    Navigation, control, git,
    groups::{self, Group},
    identity,
    profiles::{count, plain_if},
    typed_character,
};

pub struct GroupDialog {
    targets: Vec<PathBuf>,
    file: PathBuf,
    profiles_file: PathBuf,
    home: Option<PathBuf>,
    groups: Vec<Group>,
    nav: Navigation,
    /// "New group…" chosen: the name typed so far, and why the last one
    /// could not be used.
    name: Option<(String, Option<String>)>,
}

pub enum Step {
    Stay,
    Cancel,
    /// Done: the notice to show, and the result of setting the group's
    /// profile in the repositories when it has one.
    Done(String, Option<Receiver<String>>),
}

impl GroupDialog {
    /// The dialog for `targets`, or why `groups.yml` cannot be used.
    pub fn open(targets: Vec<PathBuf>) -> Result<Self, String> {
        let directory = crate::config::Config::directory().map_err(|error| error.to_string())?;
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        Self::create(targets, &directory, home)
    }

    fn create(
        targets: Vec<PathBuf>,
        directory: &Path,
        home: Option<PathBuf>,
    ) -> Result<Self, String> {
        let file = directory.join("groups.yml");
        let groups = groups::load(&file, home.as_deref())
            .map_err(|error| format!("Fix groups.yml first: {error}"))?;
        let mut nav = Navigation::default();
        nav.select(0, groups.len() + 1);
        Ok(Self {
            targets,
            file,
            profiles_file: directory.join("profiles.yml"),
            home,
            groups,
            nav,
            name: None,
        })
    }

    /// Whether a group name is being typed, so keys are text.
    pub fn typing(&self) -> bool {
        self.name.is_some()
    }

    pub fn handle(&mut self, key: KeyEvent) -> Step {
        if let Some((value, error)) = &mut self.name {
            match key.code {
                KeyCode::Esc => self.name = None,
                KeyCode::Enter => {
                    let name = value.trim().to_owned();
                    if name.is_empty() {
                        *error = Some("Give the group a name".into());
                    } else if self.groups.iter().any(|group| group.name == name) {
                        *error = Some(format!("A group named {name} exists already"));
                    } else {
                        self.groups.push(Group {
                            name,
                            ..Group::default()
                        });
                        return self.join(self.groups.len() - 1);
                    }
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                _ if control(key, 'w') || control(key, 'u') => value.clear(),
                _ => {
                    if let Some(ch) = typed_character(key) {
                        value.push(ch);
                    }
                }
            }
            return Step::Stay;
        }
        match key.code {
            KeyCode::Esc => Step::Cancel,
            KeyCode::Enter => match self.nav.state.selected() {
                Some(group) if group < self.groups.len() => self.join(group),
                _ => {
                    self.name = Some((String::new(), None));
                    Step::Stay
                }
            },
            _ if typed_character(key) == Some('q') => Step::Cancel,
            _ => {
                self.nav.handle(key, self.groups.len() + 1);
                Step::Stay
            }
        }
    }

    /// Put the repositories in `group`, save, and set its profile in them.
    fn join(&mut self, group: usize) -> Step {
        groups::join(&mut self.groups, group, &self.targets);
        if let Err(error) = groups::save(&self.file, self.home.as_deref(), &self.groups) {
            return Step::Done(format!("groups.yml: {error}"), None);
        }
        let group = &self.groups[group];
        let added = format!(
            "Added {} to group {}",
            count(self.targets.len()),
            git::label(&group.name)
        );
        let Some(name) = group.profile.clone() else {
            return Step::Done(added, None);
        };
        let profile = identity::load_profiles(&self.profiles_file)
            .ok()
            .and_then(|profiles| profiles.into_iter().find(|profile| profile.name == name));
        let Some(profile) = profile else {
            return Step::Done(
                format!("{added}; its profile {name} is gone, so nothing else changed"),
                None,
            );
        };
        let targets = std::mem::take(&mut self.targets);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut failed = Vec::new();
            for target in &targets {
                if let Err(error) = identity::apply(target, &profile) {
                    failed.push(format!("{}: {error}", target.display()));
                }
            }
            let set = targets.len() - failed.len();
            let mut message = format!(
                "Set profile {} in {} of {}",
                profile.name,
                set,
                count(targets.len())
            );
            if let Some(first) = failed.first() {
                message.push_str(&format!("; failed: {first}"));
            }
            let _ = sender.send(message);
        });
        Step::Done(
            format!("{added}; setting its profile {name}…"),
            Some(receiver),
        )
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let width = area.width.saturating_sub(4).min(72);
        if let Some((value, error)) = &self.name {
            let mut lines = vec![Line::from(vec![
                Span::styled("Name ", Color::Cyan),
                Span::raw(git::label(value)),
                Span::styled("▏", Color::Cyan),
            ])];
            if let Some(error) = error {
                lines.push(Line::styled(
                    git::label(error),
                    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }
            let height = u16::try_from(lines.len()).unwrap_or(1).saturating_add(2);
            let popup = crate::actions::centered(area, width.min(60), height);
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Paragraph::new(lines).block(
                    Block::bordered()
                        .border_type(BorderType::Rounded)
                        .title(Line::styled(
                            format!(" New group for {} ", count(self.targets.len())),
                            Style::new().add_modifier(Modifier::BOLD),
                        ))
                        .title_bottom(Line::styled(
                            " Enter save · ^W clear · Esc back ",
                            Color::DarkGray,
                        )),
                ),
                popup,
            );
            return;
        }
        let selected = self.nav.state.selected();
        let mut items: Vec<ListItem> = self
            .groups
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let line = Line::from(vec![
                    Span::styled(format!("{:<20} ", git::label(&group.name)), Color::Cyan),
                    Span::styled(
                        format!(
                            "{} · {}",
                            group
                                .profile
                                .as_deref()
                                .map_or("no profile".into(), git::label),
                            count(group.repos.len())
                        ),
                        Color::DarkGray,
                    ),
                ]);
                ListItem::new(plain_if(Some(index) == selected, vec![line]))
            })
            .collect();
        items.push(ListItem::new(plain_if(
            selected == Some(self.groups.len()),
            vec![Line::styled("New group…", Color::Green)],
        )));
        let height = u16::try_from(items.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        let popup = crate::actions::centered(area, width, height);
        frame.render_widget(Clear, popup);
        let list = List::new(items)
            .block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(Line::styled(
                        format!(" Put {} in a group ", count(self.targets.len())),
                        Style::new().add_modifier(Modifier::BOLD),
                    ))
                    .title_bottom(Line::styled(" Enter choose · Esc cancel ", Color::DarkGray)),
            )
            .highlight_symbol("› ")
            .highlight_style(crate::theme::get().selection(true));
        self.nav.set_page(popup.height);
        frame.render_stateful_widget(list, popup, &mut self.nav.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Profile;

    fn press(dialog: &mut GroupDialog, code: KeyCode) -> Step {
        dialog.handle(KeyEvent::from(code))
    }

    #[test]
    fn puts_repositories_in_a_group_and_sets_its_profile() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repos: Vec<PathBuf> = ["one", "two"].iter().map(|name| root.join(name)).collect();
        for repo in &repos {
            let status = std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(repo)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let config = root.join("config");
        let work = Profile {
            name: "work".into(),
            email: Some("work@example.com".into()),
            ..Profile::default()
        };
        identity::save_profiles(&config.join("profiles.yml"), &[work]).unwrap();
        let clients = Group {
            name: "clients".into(),
            profile: Some("work".into()),
            ..Group::default()
        };
        groups::save(&config.join("groups.yml"), None, &[clients]).unwrap();

        // An existing group: its profile is set in both repositories.
        let mut dialog = GroupDialog::create(repos.clone(), &config, None).unwrap();
        let Step::Done(notice, Some(job)) = press(&mut dialog, KeyCode::Enter) else {
            panic!("the group was not chosen");
        };
        assert!(
            notice.starts_with("Added 2 repositories to group clients"),
            "{notice}"
        );
        assert_eq!(
            job.recv().unwrap(),
            "Set profile work in 2 of 2 repositories"
        );
        for repo in &repos {
            assert_eq!(
                identity::read(repo).unwrap().profile.as_deref(),
                Some("work")
            );
        }

        // A new group: named in place, and the repositories move to it.
        let mut dialog = GroupDialog::create(repos[..1].to_vec(), &config, None).unwrap();
        press(&mut dialog, KeyCode::Char('j'));
        assert!(matches!(press(&mut dialog, KeyCode::Enter), Step::Stay));
        assert!(dialog.typing());
        for ch in "clients".chars() {
            press(&mut dialog, KeyCode::Char(ch));
        }
        assert!(
            matches!(press(&mut dialog, KeyCode::Enter), Step::Stay),
            "the name is taken"
        );
        press(&mut dialog, KeyCode::Backspace);
        let Step::Done(notice, None) = press(&mut dialog, KeyCode::Enter) else {
            panic!("the new group was not made");
        };
        assert_eq!(notice, "Added 1 repository to group client");
        let saved = groups::load(&config.join("groups.yml"), None).unwrap();
        assert_eq!(saved[0].repos, [repos[1].clone()]);
        assert_eq!(saved[1].repos, [repos[0].clone()]);
    }
}
