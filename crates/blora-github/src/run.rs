// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

use crate::error::{GithubError, Result};
#[cfg(test)]
use crate::git::Repo;
#[cfg(test)]
use crate::http::Http;
use crate::mention::{self, DEFAULT_MENTIONS};

mod branch;
mod context;
mod execute;
mod notifications;
mod preserve;
mod prompt_build;
pub use execute::execute;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Skipped,
    DryRun,
    Completed,
    Failed,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub status: Status,
    pub detail: String,
    pub prompt: String,
    pub session_id: Option<String>,
    pub branch: Option<String>,
    pub pushed: bool,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub event: Value,
    pub event_name: Option<String>,
    pub repository: Option<String>,
    pub actor: Option<String>,
    pub run_id: String,
    pub delivery_id: Option<String>,
    pub ignored_bots: Vec<String>,
    pub token: Option<String>,
    pub mentions: Vec<String>,
    pub prompt_override: Option<String>,
    pub permission: String,
    pub provider: String,
    pub model: String,
    /// When non-empty, exchange a GitHub Actions OIDC assertion for CrewRouter
    /// gateway tokens after the commenter passes the write-permission check.
    pub crewrouter_oidc_base: String,
    pub max_turns: u32,
    pub dry_run: bool,
    pub api_base: String,
    pub git_host: String,
    pub attachment_dir: PathBuf,
    pub session_export_path: Option<PathBuf>,
    pub workspace: PathBuf,
    pub now: DateTime<Utc>,
}

impl Config {
    #[must_use]
    pub fn new(event: Value) -> Self {
        Self {
            event,
            event_name: None,
            repository: None,
            actor: None,
            run_id: "100".into(),
            delivery_id: None,
            ignored_bots: vec!["blora-agent[bot]".into()],
            token: Some("token-for-tests".into()),
            mentions: mention::parse_mention_list(DEFAULT_MENTIONS),
            prompt_override: None,
            permission: "auto".into(),
            provider: String::new(),
            model: String::new(),
            crewrouter_oidc_base: String::new(),
            max_turns: 24,
            dry_run: false,
            api_base: "https://api.github.com".into(),
            git_host: "github.com".into(),
            attachment_dir: std::env::temp_dir().join("blora-attachments"),
            session_export_path: None,
            workspace: PathBuf::from("."),
            now: Utc.with_ymd_and_hms(2026, 9, 26, 3, 4, 5).unwrap(),
        }
    }
}

pub struct AgentRequest<'a> {
    pub workspace: &'a Path,
    pub title: &'a str,
    pub prompt: &'a str,
    pub permission: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub max_turns: u32,
    pub read_only: bool,
}

#[derive(Clone, Debug)]
pub struct AgentResponse {
    pub session_id: String,
    pub text: String,
}

pub trait AgentDriver {
    fn run(&self, request: &AgentRequest<'_>) -> Result<AgentResponse>;

    fn export(&self, _session_id: &str, _path: &Path) -> Result<()> {
        Ok(())
    }
}

pub(super) fn token_of(config: &Config) -> Result<&str> {
    config
        .token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            GithubError::new("缺少 GitHub token。设置 GITHUB_TOKEN 或 BLORA_GITHUB_TOKEN。")
        })
}

pub(super) fn report(
    status: Status,
    detail: &str,
    prompt: &str,
    session_id: Option<String>,
    branch: Option<String>,
    pushed: bool,
) -> Report {
    Report {
        status,
        detail: detail.to_string(),
        prompt: prompt.to_string(),
        session_id,
        branch,
        pushed,
    }
}

pub(super) fn failed(detail: &str) -> Report {
    report(Status::Failed, detail, "", None, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::Snapshot;
    use crate::http::{HttpRequest, HttpResponse};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct World {
        branch: String,
        head: String,
        dirty: bool,
        checkouts: Vec<String>,
        commits: Vec<String>,
        pushes: Vec<String>,
        fail_push: bool,
    }

    struct FakeRepo {
        world: Rc<RefCell<World>>,
    }

    impl Repo for FakeRepo {
        fn checkout_new(&self, branch: &str) -> Result<()> {
            let mut world = self.world.borrow_mut();
            world.branch = branch.to_string();
            world.checkouts.push(format!("new:{branch}"));
            Ok(())
        }

        fn checkout_local(&self, branch: &str, _depth: u32, _token: &str) -> Result<()> {
            let mut world = self.world.borrow_mut();
            world.branch = branch.to_string();
            world.checkouts.push(format!("local:{branch}"));
            Ok(())
        }

        fn checkout_fork(
            &self,
            _git_host: &str,
            fork_full_name: &str,
            remote_branch: &str,
            local_branch: &str,
            _depth: u32,
            _token: &str,
        ) -> Result<()> {
            let mut world = self.world.borrow_mut();
            world.branch = local_branch.to_string();
            world.checkouts.push(format!(
                "fork:{fork_full_name}:{remote_branch}:{local_branch}"
            ));
            Ok(())
        }

        fn snapshot(&self) -> Result<Snapshot> {
            let world = self.world.borrow();
            Ok(Snapshot {
                branch: world.branch.clone(),
                head: world.head.clone(),
                dirty: world.dirty,
            })
        }

        fn commit_changes(&self, message: &str, _coauthor: Option<&str>) -> Result<bool> {
            let mut world = self.world.borrow_mut();
            if !world.dirty {
                return Ok(false);
            }
            world.dirty = false;
            world.head = "committed".into();
            world.commits.push(message.to_string());
            Ok(true)
        }

        fn push(&self, _git_host: &str, full_name: &str, branch: &str, _token: &str) -> Result<()> {
            let mut world = self.world.borrow_mut();
            if world.fail_push {
                return Err(GithubError::new("推送被拒绝"));
            }
            world.pushes.push(format!("{full_name}:{branch}"));
            Ok(())
        }

        fn diff_stat(&self) -> Result<String> {
            Ok("src.txt | 1 +".into())
        }
    }

    struct FakeHttp {
        calls: RefCell<Vec<(String, String)>>,
        permission: String,
        pull_head: String,
        pull_base: String,
        existing_prs: String,
        existing_issue_prs: String,
        repeated_comment_marker: String,
    }

    impl Http for FakeHttp {
        fn send(&self, request: &HttpRequest<'_>) -> Result<HttpResponse> {
            self.calls
                .borrow_mut()
                .push((request.method.to_string(), request.url.to_string()));
            let url = request.url.split('?').next().unwrap_or(request.url);
            let body: Vec<u8> = if url.ends_with("/collaborators/alice/permission")
                || url.contains("/collaborators/")
            {
                format!(r#"{{"permission":"{}"}}"#, self.permission).into_bytes()
            } else if url.ends_with("/repos/acme/app") {
                br#"{"default_branch":"main"}"#.to_vec()
            } else if url.contains("/issues/4/comments") && request.method == "GET" {
                if self.repeated_comment_marker.is_empty() {
                    r#"[{"id":11,"body":"/blora 只解释","user":{"login":"alice"},"created_at":"2026-09-26"}]"#
                        .as_bytes()
                        .to_vec()
                } else {
                    format!(
                        r#"[{{"id":20,"body":"previous reply {}","user":{{"login":"blora-agent[bot]"}}}}]"#,
                        self.repeated_comment_marker
                    )
                    .into_bytes()
                }
            } else if url.ends_with("/issues/4") && request.method == "GET" {
                r#"{"title":"登录失败","body":"无法登录","state":"open","user":{"login":"bob"},"created_at":"2026-09-26"}"#
                    .as_bytes()
                    .to_vec()
            } else if url.contains("/pulls/8/files") {
                br#"[{"filename":"src/main.rs","status":"modified","additions":2,"deletions":1}]"#
                    .to_vec()
            } else if url.contains("/pulls/8/comments")
                || url.contains("/pulls/8/reviews")
                || url.contains("/issues/8/comments") && request.method == "GET"
            {
                b"[]".to_vec()
            } else if url.ends_with("/pulls/8") {
                format!(
                    r#"{{"title":"按钮","body":"改按钮","state":"open","user":{{"login":"alice"}},"created_at":"2026-09-26","commits":2,"base":{{"ref":"main","repo":{{"full_name":"{}"}}}},"head":{{"ref":"feature","repo":{{"full_name":"{}"}}}}}}"#,
                    self.pull_base, self.pull_head
                )
                .into_bytes()
            } else if request.method == "POST" && url.contains("/reactions") {
                br#"{"id":9}"#.to_vec()
            } else if request.method == "POST" && url.contains("/comments") {
                br#"{"id":20}"#.to_vec()
            } else if request.method == "GET" && url.ends_with("/pulls") {
                if request.url.contains("state=open&base=main") {
                    self.existing_issue_prs.as_bytes().to_vec()
                } else {
                    self.existing_prs.as_bytes().to_vec()
                }
            } else if request.method == "POST" && url.ends_with("/pulls") {
                br#"{"number":42}"#.to_vec()
            } else if request.method == "PATCH" && url.contains("/pulls/") {
                br#"{"number":42}"#.to_vec()
            } else if request.method == "DELETE" {
                b"{}".to_vec()
            } else if url.contains("user-attachments") {
                b"image-bytes".to_vec()
            } else {
                b"{}".to_vec()
            };
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body,
            })
        }
    }

    struct FakeAgent {
        world: Rc<RefCell<World>>,
        text: String,
        dirty: bool,
        switch_to: Option<String>,
        prompts: Rc<RefCell<Vec<String>>>,
    }

    impl AgentDriver for FakeAgent {
        fn run(&self, request: &AgentRequest<'_>) -> Result<AgentResponse> {
            self.prompts.borrow_mut().push(request.prompt.to_string());
            if self.prompts.borrow().len() == 1 {
                let mut world = self.world.borrow_mut();
                if self.dirty {
                    world.dirty = true;
                }
                if let Some(branch) = &self.switch_to {
                    world.branch = branch.clone();
                }
            }
            Ok(AgentResponse {
                session_id: "ses_test".into(),
                text: if request.read_only {
                    "修好登录".into()
                } else {
                    self.text.clone()
                },
            })
        }
    }

    fn world() -> Rc<RefCell<World>> {
        Rc::new(RefCell::new(World {
            branch: "main".into(),
            head: "abc".into(),
            dirty: false,
            checkouts: Vec::new(),
            commits: Vec::new(),
            pushes: Vec::new(),
            fail_push: false,
        }))
    }

    fn issue_event(body: &str) -> Value {
        serde_json::json!({
            "eventName": "issue_comment",
            "actor": "alice",
            "repo": {"owner": "acme", "repo": "app"},
            "payload": {
                "issue": {"number": 4, "title": "登录失败", "body": "无法登录"},
                "comment": {"id": 11, "body": body}
            }
        })
    }

    struct CaseResult {
        report: Report,
        world: Rc<RefCell<World>>,
        prompts: Rc<RefCell<Vec<String>>>,
        http: FakeHttp,
    }

    fn run_case(
        event: Value,
        agent_text: &str,
        dirty: bool,
        switch_to: Option<&str>,
        http: FakeHttp,
    ) -> CaseResult {
        let world = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let repo = FakeRepo {
            world: Rc::clone(&world),
        };
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: agent_text.into(),
            dirty,
            switch_to: switch_to.map(str::to_owned),
            prompts: Rc::clone(&prompts),
        };
        let mut config = Config::new(event);
        config.attachment_dir =
            std::env::temp_dir().join(format!("blora-attachments-test-{}", std::process::id()));
        let report = execute(&config, &http, &repo, &agent).unwrap();
        CaseResult {
            report,
            world,
            prompts,
            http,
        }
    }

    fn http() -> FakeHttp {
        FakeHttp {
            calls: RefCell::new(Vec::new()),
            permission: "write".into(),
            pull_head: "acme/app".into(),
            pull_base: "acme/app".into(),
            existing_prs: "[]".into(),
            existing_issue_prs: "[]".into(),
            repeated_comment_marker: String::new(),
        }
    }

    #[test]
    fn explain_does_not_push_or_open_a_pull_request() {
        let CaseResult {
            report,
            world,
            prompts,
            http,
        } = run_case(
            issue_event("/blora 只解释原因"),
            "这是总结",
            false,
            None,
            http(),
        );
        assert_eq!(report.status, Status::Completed);
        assert!(!report.pushed);
        assert!(world.borrow().commits.is_empty());
        assert!(world.borrow().pushes.is_empty());
        assert!(report.detail.contains("这是总结"));
        assert!(!report.detail.contains("Pull Request #"));
        let prompt = &prompts.borrow()[0];
        assert!(prompt.contains("登录失败"));
        assert!(prompt.contains("只解释原因"));
        assert!(prompt.contains("自动提交、推送"));
        assert!(!prompt.contains("alice 于"));
        assert!(
            http.calls
                .borrow()
                .iter()
                .all(|(method, url)| !(method == "POST" && url.contains("/pulls")))
        );
        assert!(world.borrow().checkouts[0].starts_with("new:blora/issue4-"));
    }

    #[test]
    fn edits_are_pushed_and_open_a_pull_request() {
        let CaseResult {
            report,
            world,
            prompts,
            http,
        } = run_case(
            issue_event("@blora 请修好登录"),
            "已经修好",
            true,
            None,
            http(),
        );
        assert_eq!(report.status, Status::Completed);
        assert!(report.pushed);
        assert_eq!(world.borrow().commits.len(), 1);
        assert!(world.borrow().pushes[0].contains("acme/app:blora/issue4-"));
        assert!(report.detail.contains("已推送到"));
        assert!(report.detail.contains("Pull Request #42"));
        assert!(
            report
                .detail
                .contains("https://github.com/acme/app/pull/42")
        );
        assert_eq!(prompts.borrow().len(), 2);
        assert!(
            http.calls
                .borrow()
                .iter()
                .any(|(method, url)| method == "POST" && url.contains("/pulls"))
        );
    }

    #[test]
    fn existing_pr_is_updated_instead_of_duplicating() {
        let mut api = http();
        api.existing_prs = r#"[{"number":7,"head":{"ref":"blora/issue4-20260926030405"}}]"#.into();
        let CaseResult { report, http, .. } = run_case(
            issue_event("@blora 请修好登录"),
            "已经修好",
            true,
            None,
            api,
        );
        assert!(report.detail.contains("Pull Request #7"));
        assert!(
            http.calls
                .borrow()
                .iter()
                .any(|(method, url)| method == "PATCH" && url.contains("/pulls/7"))
        );
        assert!(
            http.calls
                .borrow()
                .iter()
                .all(|(method, url)| !(method == "POST" && url.ends_with("/pulls")))
        );
    }

    #[test]
    fn issue_comment_reuses_pull_request_from_an_earlier_run() {
        let mut api = http();
        api.existing_issue_prs = r#"[{"number":7,"head":{"ref":"blora/issue4-20260101000000","repo":{"full_name":"acme/app"}}}]"#.into();
        let CaseResult {
            report,
            world,
            http,
            ..
        } = run_case(
            issue_event("@blora 继续修复登录"),
            "继续修好",
            true,
            None,
            api,
        );
        assert_eq!(report.status, Status::Completed);
        assert!(report.detail.contains("Pull Request #7"));
        assert_eq!(
            report.branch.as_deref(),
            Some("blora/issue4-20260101000000")
        );
        assert!(
            world
                .borrow()
                .checkouts
                .contains(&"local:blora/issue4-20260101000000".into())
        );
        assert!(world.borrow().pushes[0].ends_with(":blora/issue4-20260101000000"));
        assert!(
            http.calls
                .borrow()
                .iter()
                .all(|(method, url)| !(method == "POST" && url.ends_with("/pulls")))
        );
    }

    #[test]
    fn repeated_comment_is_skipped_using_the_dedup_marker() {
        let mut api = http();
        api.repeated_comment_marker = "<!-- blora-trigger:comment:11 -->".into();
        let mut config = Config::new(issue_event("@blora 请修好登录"));
        config.attachment_dir =
            std::env::temp_dir().join(format!("blora-attachments-test-{}", std::process::id()));
        let world = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let repo = FakeRepo {
            world: Rc::clone(&world),
        };
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: "不应执行".into(),
            dirty: false,
            switch_to: None,
            prompts: Rc::clone(&prompts),
        };
        let report = execute(&config, &api, &repo, &agent).unwrap();
        assert_eq!(report.status, Status::Skipped);
        assert!(report.detail.contains("已经处理过"));
        assert!(prompts.borrow().is_empty());
    }

    #[test]
    fn ignored_bot_comment_is_skipped_before_github_calls() {
        let mut event = issue_event("/blora 修好");
        event["payload"]["comment"]["user"] = serde_json::json!({"login": "blora-agent[bot]"});
        let mut config = Config::new(event);
        config.attachment_dir =
            std::env::temp_dir().join(format!("blora-attachments-test-{}", std::process::id()));
        let http = http();
        let world = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let repo = FakeRepo {
            world: Rc::clone(&world),
        };
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: "不应执行".into(),
            dirty: false,
            switch_to: None,
            prompts: Rc::clone(&prompts),
        };
        let report = execute(&config, &http, &repo, &agent).unwrap();
        assert_eq!(report.status, Status::Skipped);
        assert!(report.detail.contains("忽略"));
        assert!(http.calls.borrow().is_empty());
        assert!(prompts.borrow().is_empty());
    }

    #[test]
    fn non_blora_bot_can_still_trigger_when_not_ignored() {
        let mut event = issue_event("/blora 检查依赖");
        event["payload"]["comment"]["user"] = serde_json::json!({"login": "dependabot[bot]"});
        let report = run_case(event, "检查完成", false, None, http()).report;
        assert_eq!(report.status, Status::Completed);
    }

    #[test]
    fn switched_branch_is_left_alone() {
        let CaseResult { report, world, .. } = run_case(
            issue_event("/blora 修好"),
            "自己开了分支",
            true,
            Some("feature/mine"),
            http(),
        );
        assert!(!report.pushed);
        assert!(world.borrow().pushes.is_empty());
        assert!(world.borrow().commits.is_empty());
    }

    #[test]
    fn read_permission_does_not_run_the_agent() {
        let mut api = http();
        api.permission = "read".into();
        let CaseResult {
            report, prompts, ..
        } = run_case(issue_event("/blora 修好"), "不会运行", true, None, api);
        assert_eq!(report.status, Status::Failed);
        assert!(report.detail.contains("没有写权限"));
        assert!(prompts.borrow().is_empty());
    }

    #[test]
    fn crewrouter_oidc_exchange_only_starts_after_permission_check() {
        // Unprivileged commenter is rejected before any CrewRouter token exchange.
        let mut api = http();
        api.permission = "read".into();
        let mut config = Config::new(issue_event("/blora 修好"));
        config.crewrouter_oidc_base = "https://router.example.com".into();
        let http_clone = api;
        let world_rc = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let report = execute(
            &config,
            &http_clone,
            &FakeRepo {
                world: Rc::clone(&world_rc),
            },
            &FakeAgent {
                world: world_rc,
                text: "不应执行".into(),
                dirty: false,
                switch_to: None,
                prompts: Rc::clone(&prompts),
            },
        )
        .unwrap();
        assert_eq!(report.status, Status::Failed);
        assert!(report.detail.contains("没有写权限"), "{}", report.detail);
        assert!(prompts.borrow().is_empty());

        // Privileged commenter passes permission check and fails at OIDC exchange
        // (no runner OIDC environment in unit tests), without running the agent.
        assert!(std::env::var("ACTIONS_ID_TOKEN_REQUEST_URL").is_err());
        let api = http();
        let mut config = Config::new(issue_event("/blora 修好"));
        config.crewrouter_oidc_base = "https://router.example.com".into();
        config.attachment_dir =
            std::env::temp_dir().join(format!("blora-attachments-test-{}", std::process::id()));
        let world_rc = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let report = execute(
            &config,
            &api,
            &FakeRepo {
                world: Rc::clone(&world_rc),
            },
            &FakeAgent {
                world: world_rc,
                text: "不应执行".into(),
                dirty: false,
                switch_to: None,
                prompts: Rc::clone(&prompts),
            },
        )
        .unwrap();
        assert_eq!(report.status, Status::Failed);
        assert!(
            report.detail.contains("CrewRouter OIDC 初始化失败"),
            "{}",
            report.detail
        );
        assert!(prompts.borrow().is_empty());
    }

    #[test]
    fn partial_mention_skips_without_calling_github() {
        let http = http();
        let CaseResult {
            report,
            prompts,
            http,
            ..
        } = run_case(issue_event("see /blora-docs"), "no", false, None, http);
        assert_eq!(report.status, Status::Skipped);
        assert!(prompts.borrow().is_empty());
        assert!(http.calls.borrow().is_empty());
    }

    #[test]
    fn at_mention_inside_a_sentence_runs() {
        let CaseResult {
            report, prompts, ..
        } = run_case(
            issue_event("你好 @blora 看一下这个报错"),
            "看过了",
            false,
            None,
            http(),
        );
        assert_eq!(report.status, Status::Completed);
        assert!(prompts.borrow()[0].contains("看一下这个报错"));
        let _ = report;
    }

    #[test]
    fn schedule_without_prompt_fails_and_with_prompt_pushes() {
        let event = serde_json::json!({
            "eventName": "schedule",
            "repo": "acme/app",
            "payload": {"schedule": "0 0 * * *"}
        });
        let err = execute(
            &Config::new(event.clone()),
            &http(),
            &FakeRepo { world: world() },
            &FakeAgent {
                world: world(),
                text: "x".into(),
                dirty: false,
                switch_to: None,
                prompts: Rc::new(RefCell::new(Vec::new())),
            },
        );
        assert!(err.unwrap_err().message.contains("prompt"));

        let mut config = Config::new(event);
        config.prompt_override = Some("检查依赖更新".into());
        let world = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: "没有需要更新的".into(),
            dirty: true,
            switch_to: None,
            prompts,
        };
        let report = execute(
            &config,
            &http(),
            &FakeRepo {
                world: Rc::clone(&world),
            },
            &agent,
        )
        .unwrap();
        assert_eq!(report.status, Status::Completed);
        assert!(report.pushed);
        assert!(world.borrow().checkouts[0].contains("schedule"));
    }

    #[test]
    fn automation_runs_with_different_run_ids_are_not_skipped() {
        let mut event = serde_json::json!({
            "eventName": "schedule",
            "repo": "acme/app",
            "run_id": 201,
            "payload": {"schedule": "0 0 * * *"}
        });
        event["workflow"] = serde_json::json!("scheduled.yml");
        let mut first_config = Config::new(event.clone());
        first_config.run_id = "201".into();
        first_config.prompt_override = Some("检查依赖更新".into());
        let first_world = world();
        let first = execute(
            &first_config,
            &http(),
            &FakeRepo {
                world: Rc::clone(&first_world),
            },
            &FakeAgent {
                world: Rc::clone(&first_world),
                text: "第一次检查".into(),
                dirty: true,
                switch_to: None,
                prompts: Rc::new(RefCell::new(Vec::new())),
            },
        )
        .unwrap();
        assert_eq!(first.status, Status::Completed);

        let mut second_event = event;
        second_event["run_id"] = serde_json::json!(202);
        let mut api = http();
        api.existing_prs = r#"[]"#.into();
        let world = world();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let repo = FakeRepo {
            world: Rc::clone(&world),
        };
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: "第二次检查".into(),
            dirty: false,
            switch_to: None,
            prompts: Rc::clone(&prompts),
        };
        let mut config = Config::new(second_event);
        config.run_id = "202".into();
        config.prompt_override = Some("检查依赖更新".into());
        let report = execute(&config, &api, &repo, &agent).unwrap();
        assert_ne!(report.status, Status::Skipped);
        assert!(!prompts.borrow().is_empty());
    }

    #[test]
    fn schedule_run_id_is_used_for_dedup_marker_and_branch() {
        let event = serde_json::json!({
            "eventName": "schedule",
            "repo": "acme/app",
            "run_id": 201,
            "payload": {"schedule": "0 0 * * *"}
        });
        let parsed = crate::event::parse(&event, &crate::event::ParseHint::default()).unwrap();
        let marker = crate::prompt::dedup_marker(&parsed, "201");
        assert!(marker.starts_with("<!-- blora-trigger:"));
        let branch = execute(
            &Config::new(event),
            &http(),
            &FakeRepo { world: world() },
            &FakeAgent {
                world: world(),
                text: "x".into(),
                dirty: false,
                switch_to: None,
                prompts: Rc::new(RefCell::new(Vec::new())),
            },
        );
        assert!(branch.is_err());
    }

    #[test]
    fn local_pull_request_checks_out_head_and_fork_checks_out_fork() {
        let local = serde_json::json!({
            "eventName": "issue_comment",
            "actor": "alice",
            "repo": "acme/app",
            "payload": {
                "issue": {"number": 8, "pull_request": {"url": "https://example.test"}},
                "comment": {"id": 3, "body": "/blora 总结这个 PR"}
            }
        });
        let CaseResult {
            report,
            world,
            prompts,
            ..
        } = run_case(local, "总结", false, None, http());
        assert_eq!(report.status, Status::Completed);
        assert_eq!(world.borrow().checkouts, vec!["local:feature".to_string()]);
        assert!(prompts.borrow()[0].contains("src/main.rs"));

        let mut fork_http = http();
        fork_http.pull_head = "alice/app".into();
        let fork_event = serde_json::json!({
            "eventName": "pull_request_review_comment",
            "actor": "alice",
            "repo": "acme/app",
            "payload": {
                "pull_request": {"number": 8},
                "comment": {
                    "id": 5,
                    "body": "@blora",
                    "path": "src/main.rs",
                    "line": 12,
                    "diff_hunk": "@@ -1 +1 @@\n-old\n+new"
                }
            }
        });
        let CaseResult {
            report,
            world,
            prompts,
            ..
        } = run_case(fork_event, "审查意见", false, None, fork_http);
        assert_eq!(report.status, Status::Completed);
        assert!(world.borrow().checkouts[0].starts_with("fork:alice/app:feature:"));
        assert!(prompts.borrow()[0].contains("src/main.rs"));
        assert!(prompts.borrow()[0].contains("不要修改文件"));
    }

    #[test]
    fn dry_run_prints_prompt_without_the_agent() {
        let mut config = Config::new(issue_event("/ba 解释一下"));
        config.dry_run = true;
        config.token = None;
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let report = execute(
            &config,
            &http(),
            &FakeRepo { world: world() },
            &FakeAgent {
                world: world(),
                text: "no".into(),
                dirty: false,
                switch_to: None,
                prompts: Rc::clone(&prompts),
            },
        )
        .unwrap();
        assert_eq!(report.status, Status::DryRun);
        assert!(report.prompt.contains("解释一下"));
        assert!(report.prompt.contains("登录失败"));
        assert!(prompts.borrow().is_empty());
    }

    #[test]
    fn push_failure_is_reported() {
        let world = world();
        world.borrow_mut().fail_push = true;
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let agent = FakeAgent {
            world: Rc::clone(&world),
            text: "改了".into(),
            dirty: true,
            switch_to: None,
            prompts,
        };
        let report = execute(
            &Config::new(issue_event("/blora 修好")),
            &http(),
            &FakeRepo { world },
            &agent,
        )
        .unwrap();
        assert_eq!(report.status, Status::Failed);
        assert!(report.detail.contains("推送被拒绝"));
    }
}
