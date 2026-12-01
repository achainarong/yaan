use std::{io, path::Path};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

use crate::{config::Config, git};

struct Repository<'a> {
    provider: &'a str,
    host: &'a str,
    path: String,
}

impl<'a> Repository<'a> {
    fn from_remote(remote: &'a str, config: &'a Config) -> io::Result<Self> {
        let url = git::remote_web_url(remote)
            .ok_or_else(|| io::Error::other("Remote is not a browser-compatible Git URL"))?;
        let (host, path) = url
            .split_once("://")
            .and_then(|(_, address)| address.split_once('/'))
            .ok_or_else(|| io::Error::other("Remote URL has no repository path"))?;
        let domain = host
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (provider, web_host) = config
            .services
            .get(&host.to_ascii_lowercase())
            .or_else(|| config.services.get(&domain))
            .and_then(|definition| definition.split_once(':'))
            .or(match domain.as_str() {
                "github.com" => Some(("github", "github.com")),
                "gitlab.com" => Some(("gitlab", "gitlab.com")),
                "bitbucket.org" => Some(("bitbucket", "bitbucket.org")),
                "dev.azure.com" | "ssh.dev.azure.com" | "vs-ssh.visualstudio.com" => {
                    Some(("azuredevops", "dev.azure.com"))
                }
                "gitea.com" => Some(("gitea", "gitea.com")),
                "try.gitea.io" => Some(("gitea", "try.gitea.io")),
                "codeberg.org" => Some(("codeberg", "codeberg.org")),
                _ => None,
            })
            .ok_or_else(|| {
                io::Error::other("Unknown Git hosting service; configure services in YAML")
            })?;
        if web_host.is_empty()
            || !web_host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
        {
            return Err(io::Error::other(
                "Invalid web domain for Git hosting service",
            ));
        }
        let path = match provider {
            "azuredevops" => {
                let path = path.strip_prefix("v3/").unwrap_or(path);
                let mut parts = path.split('/');
                match (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) {
                    (Some(org), Some(project), Some(repo), None, None)
                    | (Some(org), Some(project), Some("_git"), Some(repo), None) => {
                        format!("{org}/{project}/_git/{repo}")
                    }
                    _ => return Err(io::Error::other("Invalid Azure DevOps repository path")),
                }
            }
            "bitbucketServer" => {
                let (project, repo) = path
                    .strip_prefix("scm/")
                    .unwrap_or(path)
                    .split_once('/')
                    .filter(|(_, repo)| !repo.contains('/'))
                    .ok_or_else(|| io::Error::other("Invalid Bitbucket Server repository path"))?;
                format!("projects/{project}/repos/{repo}")
            }
            "github" | "gitlab" | "bitbucket" | "gitea" | "codeberg" if path.contains('/') => {
                path.to_owned()
            }
            _ => {
                return Err(io::Error::other(
                    "Invalid Git hosting service or repository path",
                ));
            }
        };
        Ok(Self {
            provider,
            host: web_host,
            path,
        })
    }

    fn url(&self, suffix: &str) -> String {
        format!("https://{}/{}{suffix}", self.host, self.path)
    }

    fn review(&self, from: &str, to: Option<&str>, fork: Option<&str>) -> String {
        use percent_encoding::AsciiSet;
        const BRANCH: &AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~');
        let from = utf8_percent_encode(from, BRANCH);
        let to = to.map(|branch| utf8_percent_encode(branch, BRANCH));
        let suffix = match self.provider {
            "gitlab" => format!(
                "/-/merge_requests/new?merge_request%5Bsource_branch%5D={from}{}",
                to.map(|to| format!("&merge_request%5Btarget_branch%5D={to}"))
                    .unwrap_or_default()
            ),
            "bitbucket" => format!(
                "/pull-requests/new?source={from}{}&t=1",
                to.map(|to| format!("&dest={to}")).unwrap_or_default()
            ),
            "bitbucketServer" => format!(
                "/pull-requests?create{}&sourceBranch={from}",
                to.map(|to| format!("&targetBranch={to}"))
                    .unwrap_or_default()
            ),
            "azuredevops" => format!(
                "/pullrequestcreate?sourceRef={from}{}",
                to.map(|to| format!("&targetRef={to}")).unwrap_or_default()
            ),
            _ => {
                let mut compare = String::from("/compare/");
                if let Some(to) = to {
                    compare.push_str(&format!("{to}..."));
                }
                if let Some(fork) = fork {
                    compare.push_str(&format!("{}:", utf8_percent_encode(fork, BRANCH)));
                }
                compare.push_str(&from.to_string());
                if self.provider == "github" {
                    compare.push_str("?expand=1");
                }
                compare
            }
        };
        self.url(&suffix)
    }
}

fn remote_url(path: &Path, remote: &str) -> io::Result<String> {
    git::text(path, ["remote", "get-url", "--", remote])
        .map_err(|_| io::Error::other(format!("No Git remote named {}", git::label(remote))))
}

pub fn review_url(
    path: &Path,
    config: &Config,
    branch: &str,
    target: Option<(&str, &str)>,
) -> io::Result<String> {
    let remote = git::text(
        path,
        ["config", "--get", &format!("branch.{branch}.remote")],
    )
    .ok()
    .filter(|remote| remote != ".")
    .ok_or_else(|| io::Error::other("Cannot open a pull request for a branch with no upstream"))?;
    let reference = git::text(path, ["config", "--get", &format!("branch.{branch}.merge")])
        .ok()
        .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned))
        .ok_or_else(|| {
            io::Error::other("Cannot open a pull request for a branch with no upstream")
        })?;
    let remote_url_value = remote_url(path, &remote)?;
    let source = Repository::from_remote(&remote_url_value, config)?;
    let Some((target_remote, target_branch)) = target else {
        return Ok(source.review(&reference, None, None));
    };
    git::output(
        path,
        ["check-ref-format", &format!("refs/heads/{target_branch}")],
    )
    .map_err(|_| io::Error::other("Enter a valid target branch"))?;
    let target_url = remote_url(path, target_remote)?;
    let destination = Repository::from_remote(&target_url, config)?;
    let fork = if (source.host, &source.path) == (destination.host, &destination.path) {
        None
    } else if source.provider == "github"
        && destination.provider == "github"
        && source.host == destination.host
    {
        source.path.split_once('/').map(|(owner, _)| owner)
    } else {
        return Err(io::Error::other(
            "Cross-repository pull request links are supported on GitHub",
        ));
    };
    Ok(destination.review(&reference, Some(target_branch), fork))
}

pub fn commit_url(path: &Path, config: &Config, revision: &str) -> io::Result<String> {
    let url = git::text(path, ["symbolic-ref", "-q", "HEAD"])
        .and_then(|reference| {
            git::text(
                path,
                [
                    "for-each-ref",
                    "--format=%(upstream:remotename)",
                    &reference,
                ],
            )
        })
        .and_then(|remote| remote_url(path, &remote))
        .or_else(|_| git::browser_url(path))?;
    let repo = Repository::from_remote(&url, config)?;
    let commit = crate::rebase::commit_id(path, revision)?;
    let route = match repo.provider {
        "gitlab" => "/-/commit/",
        "bitbucket" | "bitbucketServer" => "/commits/",
        _ => "/commit/",
    };
    Ok(repo.url(&format!("{route}{commit}")))
}
