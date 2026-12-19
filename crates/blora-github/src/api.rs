// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::time::Duration;

use serde_json::{Value, json};

use crate::context::{
    FileChange, IssueContext, Note, PullContext, ReactionSite, ReviewAnchorNote, ReviewSummary,
};
use crate::error::{GithubError, Result, redact};
use crate::http::{Http, HttpRequest, RetryRuntime, SystemRetryRuntime};

pub struct GithubApi<'a, H> {
    http: &'a H,
    token: String,
    base: String,
    retry_base: Duration,
    retry_runtime: &'a dyn RetryRuntime,
}

const MAX_PAGES: usize = 20;
const MAX_RETRIES: usize = 3;
const BASE_RETRY_DELAY: Duration = Duration::from_millis(250);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const MAX_PAGE_SIZE: usize = 100;

impl<'a, H: Http> GithubApi<'a, H> {
    pub fn new(http: &'a H, token: impl Into<String>, base: impl Into<String>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            http,
            token: token.into(),
            base,
            retry_base: BASE_RETRY_DELAY,
            retry_runtime: &SystemRetryRuntime,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_retry_base(mut self, delay: Duration) -> Self {
        self.retry_base = delay;
        self
    }

    #[must_use]
    pub fn with_retry_runtime(mut self, runtime: &'a dyn RetryRuntime) -> Self {
        self.retry_runtime = runtime;
        self
    }

    pub fn branch(&self, owner: &str, repo: &str, name: &str) -> Result<Value> {
        self.get_json(&format!(
            "/repos/{}/{}/branches/{}",
            seg(owner),
            seg(repo),
            seg(name)
        ))
    }

    pub fn check_runs(&self, owner: &str, repo: &str, git_ref: &str) -> Result<Value> {
        self.get_all(&format!(
            "/repos/{}/{}/commits/{}/check-runs?per_page=100",
            seg(owner),
            seg(repo),
            seg(git_ref)
        ))
    }

    pub fn commit_statuses(&self, owner: &str, repo: &str, git_ref: &str) -> Result<Value> {
        self.get_json(&format!(
            "/repos/{}/{}/commits/{}/status",
            seg(owner),
            seg(repo),
            seg(git_ref)
        ))
    }

    pub fn workflow_runs(&self, owner: &str, repo: &str, workflow: Option<&str>) -> Result<Value> {
        let root = format!("/repos/{}/{}", seg(owner), seg(repo));
        let path = if let Some(workflow) = workflow.filter(|value| !value.trim().is_empty()) {
            format!(
                "{root}/actions/workflows/{}/runs?per_page=100",
                seg(workflow)
            )
        } else {
            format!("{root}/actions/runs?per_page=100")
        };
        self.get_all(&path)
    }

    pub fn search_issues(&self, query: &str, limit: usize) -> Result<Value> {
        let per_page = limit.clamp(1, MAX_PAGE_SIZE);
        self.get_paged(
            &format!(
                "/search/issues?q={}&per_page={per_page}",
                query_value(query)
            ),
            limit,
        )
    }

    pub fn search_pull_requests(&self, query: &str, limit: usize) -> Result<Value> {
        let per_page = limit.clamp(1, MAX_PAGE_SIZE);
        self.get_paged(
            &format!(
                "/search/issues?q={}&per_page={per_page}",
                query_value(query)
            ),
            limit,
        )
    }

    pub fn releases(&self, owner: &str, repo: &str, limit: usize) -> Result<Value> {
        let per_page = limit.clamp(1, MAX_PAGE_SIZE);
        self.get_paged(
            &format!(
                "/repos/{}/{}/releases?per_page={per_page}",
                seg(owner),
                seg(repo)
            ),
            limit,
        )
    }

    pub fn release(&self, owner: &str, repo: &str, tag: &str) -> Result<Value> {
        self.get_json(&format!(
            "/repos/{}/{}/releases/tags/{}",
            seg(owner),
            seg(repo),
            seg(tag)
        ))
    }

    pub fn contents(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        git_ref: Option<&str>,
    ) -> Result<Value> {
        let encoded_path = path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(seg)
            .collect::<Vec<_>>()
            .join("/");
        let suffix = git_ref
            .filter(|value| !value.trim().is_empty())
            .map(|value| format!("?ref={}", query(value)))
            .unwrap_or_default();
        self.get_json(&format!(
            "/repos/{}/{}/contents/{encoded_path}{suffix}",
            seg(owner),
            seg(repo)
        ))
    }

    pub fn create_branch_ref(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        sha: &str,
    ) -> Result<Value> {
        self.post_json(
            &format!("/repos/{}/{}/git/refs", seg(owner), seg(repo)),
            &json!({"ref": format!("refs/heads/{branch}"), "sha": sha}),
        )
    }

    pub fn create_commit_status(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
        state: &str,
        context: &str,
        description: &str,
        target_url: Option<&str>,
    ) -> Result<Value> {
        let mut payload = json!({
            "state": state,
            "context": context,
            "description": description
        });
        if let Some(target_url) = target_url {
            payload["target_url"] = json!(target_url);
        }
        self.post_json(
            &format!("/repos/{}/{}/statuses/{}", seg(owner), seg(repo), seg(sha)),
            &payload,
        )
    }

    pub fn dispatch_repository(
        &self,
        owner: &str,
        repo: &str,
        event_type: &str,
        client_payload: &Value,
    ) -> Result<()> {
        self.post_json(
            &format!("/repos/{}/{}/dispatches", seg(owner), seg(repo)),
            &json!({"event_type": event_type, "client_payload": client_payload}),
        )?;
        Ok(())
    }

    pub fn issue(&self, owner: &str, repo: &str, number: u64) -> Result<Value> {
        self.get_json(&format!(
            "/repos/{}/{}/issues/{number}",
            seg(owner),
            seg(repo)
        ))
    }

    pub fn pull_request(&self, owner: &str, repo: &str, number: u64) -> Result<Value> {
        self.get_json(&format!(
            "/repos/{}/{}/pulls/{number}",
            seg(owner),
            seg(repo)
        ))
    }

    pub fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<u64> {
        let value = self.post_json(
            &format!("/repos/{}/{}/issues", seg(owner), seg(repo)),
            &json!({"title": title, "body": body, "labels": labels}),
        )?;
        value
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| GithubError::new("GitHub 没有返回 Issue 编号"))
    }

    pub fn update_issue(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
        state: Option<&str>,
    ) -> Result<()> {
        let mut payload = serde_json::Map::new();
        if let Some(title) = title {
            payload.insert("title".into(), json!(title));
        }
        if let Some(body) = body {
            payload.insert("body".into(), json!(body));
        }
        if let Some(state) = state {
            payload.insert("state".into(), json!(state));
        }
        self.patch_json(
            &format!("/repos/{}/{}/issues/{number}", seg(owner), seg(repo)),
            &Value::Object(payload),
        )?;
        Ok(())
    }

    pub fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        labels: &[String],
    ) -> Result<()> {
        self.post_json(
            &format!("/repos/{}/{}/issues/{number}/labels", seg(owner), seg(repo)),
            &json!({"labels": labels}),
        )?;
        Ok(())
    }

    pub fn remove_label(&self, owner: &str, repo: &str, number: u64, label: &str) -> Result<()> {
        self.delete(&format!(
            "/repos/{}/{}/issues/{number}/labels/{}",
            seg(owner),
            seg(repo),
            seg(label)
        ))
    }

    pub fn add_assignees(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        assignees: &[String],
    ) -> Result<()> {
        self.post_json(
            &format!(
                "/repos/{}/{}/issues/{number}/assignees",
                seg(owner),
                seg(repo)
            ),
            &json!({"assignees": assignees}),
        )?;
        Ok(())
    }

    pub fn set_milestone(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        milestone: Option<u64>,
    ) -> Result<()> {
        self.patch_json(
            &format!("/repos/{}/{}/issues/{number}", seg(owner), seg(repo)),
            &json!({"milestone": milestone}),
        )?;
        Ok(())
    }

    pub fn update_pull_state(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        state: &str,
    ) -> Result<()> {
        self.patch_json(
            &format!("/repos/{}/{}/pulls/{number}", seg(owner), seg(repo)),
            &json!({"state": state}),
        )?;
        Ok(())
    }

    pub fn set_pull_draft(&self, owner: &str, repo: &str, number: u64, draft: bool) -> Result<()> {
        self.patch_json(
            &format!("/repos/{}/{}/pulls/{number}", seg(owner), seg(repo)),
            &json!({"draft": draft}),
        )?;
        Ok(())
    }

    pub fn create_review(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
        event: &str,
        comments: Vec<Value>,
    ) -> Result<Value> {
        self.post_json(
            &format!("/repos/{}/{}/pulls/{number}/reviews", seg(owner), seg(repo)),
            &json!({"body": body, "event": event, "comments": comments}),
        )
    }

    pub fn create_review_comment(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
        commit_id: &str,
        path: &str,
        line: u64,
    ) -> Result<Value> {
        self.post_json(
            &format!("/repos/{}/{}/pulls/{number}/comments", seg(owner), seg(repo)),
            &json!({"body": body, "commit_id": commit_id, "path": path, "line": line, "side": "RIGHT"}),
        )
    }

    pub fn permission(&self, owner: &str, repo: &str, user: &str) -> Result<String> {
        let value = self.get_json(&format!(
            "/repos/{}/{}/collaborators/{}/permission",
            seg(owner),
            seg(repo),
            seg(user)
        ))?;
        Ok(value
            .get("permission")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    pub fn default_branch(&self, owner: &str, repo: &str) -> Result<String> {
        let value = self.get_json(&format!("/repos/{}/{}", seg(owner), seg(repo)))?;
        Ok(value
            .get("default_branch")
            .and_then(Value::as_str)
            .unwrap_or("main")
            .to_string())
    }

    /// Read repository metadata used by `blora github doctor` to verify that
    /// the resolved credential can see the configured repository.
    pub fn repository(&self, owner: &str, repo: &str) -> Result<Value> {
        self.get_json(&format!("/repos/{}/{}", seg(owner), seg(repo)))
    }

    pub fn load_issue(&self, owner: &str, repo: &str, number: u64) -> Result<IssueContext> {
        let root = format!("/repos/{}/{}", seg(owner), seg(repo));
        let issue = self.get_json(&format!("{root}/issues/{number}"))?;
        let comments = self.get_all(&format!("{root}/issues/{number}/comments?per_page=100"))?;
        Ok(IssueContext {
            number,
            title: text(&issue, "title"),
            body: text(&issue, "body"),
            author: login(&issue),
            state: text(&issue, "state"),
            created_at: text(&issue, "created_at"),
            comments: notes(&comments),
        })
    }

    pub fn load_pull(&self, owner: &str, repo: &str, number: u64) -> Result<PullContext> {
        let root = format!("/repos/{}/{}", seg(owner), seg(repo));
        let pull = self.get_json(&format!("{root}/pulls/{number}"))?;
        let files = self.get_all(&format!("{root}/pulls/{number}/files?per_page=100"))?;
        let comments = self.get_all(&format!("{root}/issues/{number}/comments?per_page=100"))?;
        let review_comments =
            self.get_all(&format!("{root}/pulls/{number}/comments?per_page=100"))?;
        let reviews = self.get_all(&format!("{root}/pulls/{number}/reviews?per_page=100"))?;
        let base = pull.get("base");
        let head = pull.get("head");
        Ok(PullContext {
            number,
            title: text(&pull, "title"),
            body: text(&pull, "body"),
            author: login(&pull),
            state: text(&pull, "state"),
            created_at: text(&pull, "created_at"),
            base_ref: nested(base, "ref"),
            head_ref: nested(head, "ref"),
            base_repo: repo_name(base),
            head_repo: repo_name(head),
            commits: pull.get("commits").and_then(Value::as_u64).unwrap_or(0),
            files: file_changes(&files),
            comments: notes(&comments),
            review_comments: review_notes(&review_comments),
            reviews: review_summaries(&reviews),
        })
    }

    pub fn add_eyes(&self, owner: &str, repo: &str, site: &ReactionSite) -> Result<u64> {
        let value = self.post_json(
            &reaction_path(owner, repo, site),
            &json!({"content": "eyes"}),
        )?;
        value
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| GithubError::new("GitHub 没有返回 reaction id"))
    }

    pub fn delete_reaction(
        &self,
        owner: &str,
        repo: &str,
        site: &ReactionSite,
        reaction_id: u64,
    ) -> Result<()> {
        let path = format!(
            "{}/reactions/{reaction_id}",
            reaction_path(owner, repo, site)
        );
        self.delete(&path)
    }

    pub fn comment_contains(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        needle: &str,
    ) -> Result<bool> {
        let comments = self.get_all(&format!(
            "/repos/{}/{}/issues/{number}/comments?per_page=100",
            seg(owner),
            seg(repo)
        ))?;
        Ok(comments.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("body")
                    .and_then(Value::as_str)
                    .is_some_and(|body| body.contains(needle))
            })
        }))
    }

    /// Returns the first comment body containing the marker, if any. This keeps
    /// failure recovery idempotent without re-posting a successful comment.
    pub fn find_comment_containing(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        needle: &str,
    ) -> Result<Option<String>> {
        let comments = self.comments(owner, repo, number)?;
        Ok(comments.as_array().and_then(|items| {
            items.iter().find_map(|item| {
                item.get("body")
                    .and_then(Value::as_str)
                    .filter(|body| body.contains(needle))
                    .map(ToOwned::to_owned)
            })
        }))
    }

    pub fn comments(&self, owner: &str, repo: &str, number: u64) -> Result<Value> {
        self.get_all(&format!(
            "/repos/{}/{}/issues/{number}/comments?per_page=100",
            seg(owner),
            seg(repo)
        ))
    }

    pub fn comment(&self, owner: &str, repo: &str, number: u64, body: &str) -> Result<()> {
        self.post_json(
            &format!(
                "/repos/{}/{}/issues/{number}/comments",
                seg(owner),
                seg(repo)
            ),
            &json!({"body": body}),
        )?;
        Ok(())
    }

    pub fn create_pull_request(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
    ) -> Result<u64> {
        let value = self.post_json(
            &format!("/repos/{}/{}/pulls", seg(owner), seg(repo)),
            &json!({"title": title, "head": head, "base": base, "body": body}),
        )?;
        value
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| GithubError::new("GitHub 没有返回 Pull Request 编号"))
    }

    pub fn update_pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        title: &str,
        body: &str,
    ) -> Result<()> {
        self.patch_json(
            &format!("/repos/{}/{}/pulls/{number}", seg(owner), seg(repo)),
            &json!({"title": title, "body": body}),
        )?;
        Ok(())
    }

    pub fn find_pull_request(
        &self,
        owner: &str,
        repo: &str,
        head: &str,
        base: &str,
    ) -> Result<Option<u64>> {
        let encoded = format!("{}:{}", query(owner), query(head));
        let path = format!(
            "/repos/{}/{}/pulls?state=open&head={encoded}&base={}&per_page=100",
            seg(owner),
            seg(repo),
            query(base)
        );
        let value = self.get_json(&path)?;
        Ok(value
            .as_array()
            .and_then(|pulls| {
                pulls.iter().find(|pull| {
                    pull.get("head")
                        .and_then(|head| head.get("ref"))
                        .and_then(Value::as_str)
                        == Some(head)
                })
            })
            .and_then(|pull| pull.get("number").and_then(Value::as_u64)))
    }

    /// Returns the open Pull Request linked to a Blora issue branch, if one
    /// already exists. The lookup is restricted to `owner` and a head prefix
    /// containing the issue number so a new workflow run can continue an
    /// earlier PR instead of opening a duplicate.
    pub fn find_issue_pull_request(
        &self,
        owner: &str,
        repo: &str,
        issue_number: u64,
        base: &str,
    ) -> Result<Option<PullRequestRef>> {
        let mut next = Some(format!(
            "/repos/{}/{}/pulls?state=open&base={}&per_page=100",
            seg(owner),
            seg(repo),
            query(base)
        ));
        let mut pages = 0;
        while let Some(path) = next.take() {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(GithubError::new("GitHub 分页超过上限。"));
            }
            let response = self.request_with_headers("GET", &path, None)?;
            let value = parse_json(&response.body)?;
            let pulls = value
                .as_array()
                .ok_or_else(|| GithubError::new("GitHub Pull Request 列表不是数组。"))?;
            let branch_prefix = format!("blora/issue{issue_number}-");
            if let Some(pull) = pulls.iter().find(|pull| {
                let head = pull.get("head");
                let candidate = head
                    .and_then(|head| head.get("ref"))
                    .and_then(Value::as_str)
                    .is_some_and(|head| head.starts_with(&branch_prefix));
                let repository = format!("{owner}/{repo}");
                let same_repo = head
                    .and_then(|head| head.get("repo"))
                    .and_then(|repo| repo.get("full_name"))
                    .and_then(Value::as_str);
                candidate
                    && same_repo
                        .is_some_and(|full_name| full_name.eq_ignore_ascii_case(&repository))
            }) {
                let number = pull
                    .get("number")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| GithubError::new("GitHub 没有返回 Pull Request 编号。"))?;
                let branch = pull
                    .get("head")
                    .and_then(|head| head.get("ref"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                return Ok(Some(PullRequestRef { number, branch }));
            }
            next = response
                .header("link")
                .and_then(|link| next_link(link, &self.base));
        }
        Ok(None)
    }

    fn get_json(&self, path: &str) -> Result<Value> {
        let bytes = self.request("GET", path, None)?;
        parse_json(&bytes)
    }

    fn get_all(&self, path: &str) -> Result<Value> {
        let mut items = Vec::new();
        let mut next = Some(path.to_string());
        let mut pages = 0;
        while let Some(current) = next.take() {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(GithubError::new(format!(
                    "GitHub 分页超过 {MAX_PAGES} 页：{path}"
                )));
            }
            let response = self.request_with_headers("GET", &current, None)?;
            let page = parse_json(&response.body)?;
            let values = page
                .as_array()
                .or_else(|| page.get("items").and_then(Value::as_array))
                .ok_or_else(|| GithubError::new("GitHub 列表响应不是数组"))?;
            items.extend(values.iter().cloned());
            let Some(link) = response.header("link") else {
                break;
            };
            next = next_link(link, &self.base);
        }
        Ok(Value::Array(items))
    }

    fn get_paged(&self, path: &str, limit: usize) -> Result<Value> {
        let limit = limit.clamp(1, MAX_PAGE_SIZE);
        let mut items = Vec::new();
        let mut next = Some(path.to_string());
        let mut pages = 0;
        while let Some(current) = next.take() {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(GithubError::new(format!(
                    "GitHub 分页超过 {MAX_PAGES} 页：{path}"
                )));
            }
            let response = self.request_with_headers("GET", &current, None)?;
            let page = parse_json(&response.body)?;
            let values = page
                .as_array()
                .or_else(|| page.get("items").and_then(Value::as_array))
                .ok_or_else(|| GithubError::new("GitHub 分页响应没有结果数组"))?;
            let remaining = limit.saturating_sub(items.len());
            items.extend(values.iter().take(remaining).cloned());
            if items.len() >= limit {
                break;
            }
            let Some(link) = response.header("link") else {
                break;
            };
            next = next_link(link, &self.base);
        }
        Ok(Value::Array(items))
    }

    fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let bytes = serde_json::to_vec(body)
            .map_err(|err| GithubError::new(format!("无法编码 GitHub 请求：{err}")))?;
        let response = self.request("POST", path, Some(bytes))?;
        if response.is_empty() {
            return Ok(Value::Null);
        }
        parse_json(&response)
    }

    fn patch_json(&self, path: &str, body: &Value) -> Result<Value> {
        let bytes = serde_json::to_vec(body)
            .map_err(|err| GithubError::new(format!("无法编码 GitHub 请求：{err}")))?;
        let response = self.request("PATCH", path, Some(bytes))?;
        if response.is_empty() {
            return Ok(Value::Null);
        }
        parse_json(&response)
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.request("DELETE", path, None)?;
        Ok(())
    }

    fn request(&self, method: &str, path: &str, body: Option<Vec<u8>>) -> Result<Vec<u8>> {
        Ok(self.request_with_headers(method, path, body)?.body)
    }

    fn request_with_headers(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<crate::http::HttpResponse> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            same_origin_url(path, &self.base)
                .ok_or_else(|| GithubError::new("GitHub 分页目标不在当前 API origin。"))?
        } else {
            format!("{}{path}", self.base)
        };
        let mut attempt = 0;
        loop {
            let response = self.http.send(&HttpRequest {
                method,
                url: &url,
                token: &self.token,
                body: body.as_deref(),
            })?;
            if (200..300).contains(&response.status) {
                return Ok(response);
            }
            if response.status == 403 && !rate_limited(&response) {
                return Err(github_http_error(method, path, &response).redacted(&self.token));
            }
            let limited = rate_limited(&response);
            if attempt < MAX_RETRIES && (retryable(response.status) || limited) {
                attempt += 1;
                let delay = retry_delay(
                    &response,
                    attempt,
                    self.retry_base,
                    self.retry_runtime.now_unix(),
                )
                .min(MAX_RETRY_DELAY);
                if let Err(error) = self.retry_runtime.sleep(delay) {
                    return Err(error.redacted(&self.token));
                }
                continue;
            }
            return Err(github_http_error(method, path, &response).redacted(&self.token));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRef {
    pub number: u64,
    pub branch: String,
}

fn github_http_error(
    method: &str,
    path: &str,
    response: &crate::http::HttpResponse,
) -> GithubError {
    let text = String::from_utf8_lossy(&response.body);
    let snippet: String = redact(&text, "").chars().take(300).collect();
    GithubError::new(format!(
        "GitHub API {method} {path} 返回 {}：{snippet}",
        response.status
    ))
    .with_status(response.status)
    .with_request_id(response.header("x-github-request-id").map(str::to_owned))
}

fn retryable(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

fn rate_limited(response: &crate::http::HttpResponse) -> bool {
    response.status == 429
        || response.header("x-ratelimit-remaining") == Some("0")
        || response.header("retry-after").is_some()
        || secondary_rate_limited(response)
}

fn secondary_rate_limited(response: &crate::http::HttpResponse) -> bool {
    response.status == 403
        && String::from_utf8_lossy(&response.body)
            .to_ascii_lowercase()
            .contains("secondary rate limit")
}

fn retry_delay(
    response: &crate::http::HttpResponse,
    attempt: usize,
    base: Duration,
    now: u64,
) -> Duration {
    if let Some(seconds) = response
        .header("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(seconds);
    }
    if let Some(reset) = response
        .header("x-ratelimit-reset")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        if reset > now {
            return Duration::from_secs(reset - now);
        }
    }
    let shift = u32::try_from(attempt.saturating_sub(1).min(8)).unwrap_or(0);
    base.saturating_mul(1u32 << shift)
}

fn next_link(link: &str, base: &str) -> Option<String> {
    for part in link.split(',') {
        let mut sections = part.trim().split(';');
        let target = sections.next()?.trim();
        if sections.any(|section| section.trim().eq_ignore_ascii_case("rel=\"next\"")) {
            let target = target.strip_prefix('<')?.strip_suffix('>')?;
            return same_origin_url(target, base);
        }
    }
    None
}

fn same_origin_url(target: &str, base: &str) -> Option<String> {
    let target = url::Url::parse(target).ok()?;
    let base = url::Url::parse(base).ok()?;
    if target.scheme() != base.scheme()
        || target.host_str() != base.host_str()
        || target.port_or_known_default() != base.port_or_known_default()
    {
        return None;
    }
    Some(target.to_string())
}

fn reaction_path(owner: &str, repo: &str, site: &ReactionSite) -> String {
    let root = format!("/repos/{}/{}", seg(owner), seg(repo));
    match site {
        ReactionSite::IssueComment { id } => format!("{root}/issues/comments/{id}/reactions"),
        ReactionSite::ReviewComment { id } => format!("{root}/pulls/comments/{id}/reactions"),
        ReactionSite::Issue { number } => format!("{root}/issues/{number}/reactions"),
    }
}

fn query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn query_value(value: &str) -> String {
    query(value)
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|err| {
        let snippet = String::from_utf8_lossy(bytes);
        let snippet: String = snippet.chars().take(180).collect();
        GithubError::new(format!("GitHub 返回的 JSON 无法解析：{err} {snippet}"))
    })
}

fn notes(value: &Value) -> Vec<Note> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| Note {
            id: item.get("id").and_then(Value::as_u64).unwrap_or(0),
            author: login(item),
            body: text(item, "body"),
            created_at: text(item, "created_at"),
        })
        .collect()
}

fn file_changes(value: &Value) -> Vec<FileChange> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| FileChange {
            path: text(item, "filename"),
            status: text(item, "status"),
            additions: item.get("additions").and_then(Value::as_u64).unwrap_or(0),
            deletions: item.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        })
        .collect()
}

fn review_notes(value: &Value) -> Vec<ReviewAnchorNote> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| ReviewAnchorNote {
            id: item.get("id").and_then(Value::as_u64).unwrap_or(0),
            author: login(item),
            body: text(item, "body"),
            path: text(item, "path"),
            line: item.get("line").and_then(Value::as_i64),
            created_at: text(item, "created_at"),
        })
        .collect()
}

fn review_summaries(value: &Value) -> Vec<ReviewSummary> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| ReviewSummary {
            author: login(item),
            state: text(item, "state"),
            body: text(item, "body"),
            submitted_at: text(item, "submitted_at"),
        })
        .collect()
}

fn login(value: &Value) -> String {
    value
        .get("user")
        .and_then(|user| user.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn nested(value: Option<&Value>, key: &str) -> String {
    value
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn repo_name(side: Option<&Value>) -> String {
    side.and_then(|side| side.get("repo"))
        .and_then(|repo| repo.get("full_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn seg(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpRequest, HttpResponse};
    use std::cell::RefCell;
    use std::collections::VecDeque;

    struct FakeHttp {
        calls: RefCell<Vec<String>>,
    }

    impl Http for FakeHttp {
        fn send(&self, request: &HttpRequest<'_>) -> Result<HttpResponse> {
            self.calls.borrow_mut().push(request.url.to_string());
            let body = if request.url.ends_with("/repos/acme/app/issues/4") {
                r#"{"title":"登录失败","body":"正文","state":"open","user":{"login":"alice"},"created_at":"2026-09-26"}"#
            } else if request.url.contains("/comments") {
                "[]"
            } else {
                r#"{"permission":"write"}"#
            };
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            })
        }
    }

    struct SequenceHttp {
        responses: RefCell<VecDeque<HttpResponse>>,
        calls: RefCell<Vec<(String, String, Option<Vec<u8>>)>>,
    }

    impl SequenceHttp {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: RefCell::new(responses.into()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Http for SequenceHttp {
        fn send(&self, request: &HttpRequest<'_>) -> Result<HttpResponse> {
            self.calls.borrow_mut().push((
                request.method.to_string(),
                request.url.to_string(),
                request.body.map(ToOwned::to_owned),
            ));
            self.responses
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| GithubError::new("没有预置 HTTP 响应"))
        }
    }

    fn response(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn loads_issue_without_treating_comment_url_as_the_issue() {
        let http = FakeHttp {
            calls: RefCell::new(Vec::new()),
        };
        let api = GithubApi::new(&http, "token-value-123", "https://api.github.test");
        let issue = api.load_issue("acme", "app", 4).unwrap();
        assert_eq!(issue.title, "登录失败");
        assert_eq!(issue.author, "alice");
        let permission = api.permission("acme", "app", "alice").unwrap();
        assert_eq!(permission, "write");
        let _ = api;
    }

    #[test]
    fn retries_rate_limits_and_server_errors_and_follows_same_origin_links() {
        let http = SequenceHttp::new(vec![
            response(429, &[("retry-after", "0")], "{}"),
            response(500, &[], "{}"),
            response(
                200,
                &[(
                    "link",
                    r#"<https://api.github.test/repos/acme/app/issues/4/comments?per_page=100&page=2>; rel="next""#,
                )],
                r#"[{"id":1}]"#,
            ),
            response(200, &[], r#"[{"id":2}]"#),
        ]);
        let api = GithubApi::new(&http, "token", "https://api.github.test")
            .with_retry_base(Duration::ZERO);
        let comments = api
            .get_all("/repos/acme/app/issues/4/comments?per_page=100")
            .unwrap();
        assert_eq!(comments.as_array().unwrap().len(), 2);
        let calls = http.calls.borrow();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, "GET");
        assert_eq!(calls[1].1, calls[0].1);
        assert_eq!(calls[2].1, calls[0].1);
        assert!(calls[3].1.contains("page=2"));
    }

    #[test]
    fn ignores_cross_origin_pagination_links() {
        let base = "https://api.github.test";
        assert!(
            next_link(
                r#"<https://evil.example/repos/acme/app/issues?page=2>; rel="next""#,
                base
            )
            .is_none()
        );
        assert_eq!(
            next_link(
                r#"<https://api.github.test/repos/acme/app/issues?page=2>; rel="next""#,
                base
            )
            .as_deref(),
            Some("https://api.github.test/repos/acme/app/issues?page=2")
        );
    }

    #[test]
    fn finds_the_exact_head_branch_and_encodes_slashes() {
        let http = SequenceHttp::new(vec![response(
            200,
            &[],
            r#"[{"number":1,"head":{"ref":"feature"}},{"number":2,"head":{"ref":"feature/x"}}]"#,
        )]);
        let api = GithubApi::new(&http, "token", "https://api.github.test");
        assert_eq!(
            api.find_pull_request("acme", "app", "feature/x", "main")
                .unwrap(),
            Some(2)
        );
        let calls = http.calls.borrow();
        assert!(calls[0].1.contains("head=acme:feature%2Fx"));
        assert!(calls[0].1.contains("base=main"));
    }

    #[test]
    fn finds_an_open_issue_pull_request_and_returns_its_head() {
        let http = SequenceHttp::new(vec![response(
            200,
            &[],
            r#"[{"number":64,"head":{"ref":"blora/issue7-20261218010101","repo":{"full_name":"acme/app"}}}]"#,
        )]);
        let api = GithubApi::new(&http, "token", "https://api.github.test");
        let found = api
            .find_issue_pull_request("acme", "app", 7, "main")
            .unwrap()
            .unwrap();
        assert_eq!(found.number, 64);
        assert_eq!(found.branch, "blora/issue7-20261218010101");
        let calls = http.calls.borrow();
        assert!(calls[0].1.contains("state=open"));
        assert!(calls[0].1.contains("base=main"));
    }

    #[test]
    fn updates_pull_request_with_patch() {
        let http = SequenceHttp::new(vec![response(200, &[], r#"{"number":7}"#)]);
        let api = GithubApi::new(&http, "token", "https://api.github.test");
        api.update_pull_request("acme", "app", 7, "新标题", "新正文")
            .unwrap();
        let calls = http.calls.borrow();
        assert_eq!(calls[0].0, "PATCH");
        assert!(calls[0].1.ends_with("/repos/acme/app/pulls/7"));
        let body = calls[0].2.as_deref().unwrap();
        let body: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(body["title"], "新标题");
        assert_eq!(body["body"], "新正文");
    }

    #[test]
    fn retry_runtime_is_injectable_and_errors_hide_credentials() {
        struct Runtime {
            now: u64,
            sleeps: RefCell<Vec<Duration>>,
        }

        impl RetryRuntime for Runtime {
            fn now_unix(&self) -> u64 {
                self.now
            }

            fn sleep(&self, duration: Duration) -> Result<()> {
                self.sleeps.borrow_mut().push(duration);
                Ok(())
            }
        }

        let runtime = Runtime {
            now: 1_000,
            sleeps: RefCell::new(Vec::new()),
        };
        let http = SequenceHttp::new(vec![
            response(429, &[("retry-after", "7")], "rate limited"),
            response(200, &[], r#"{"number":7}"#),
        ]);
        let api = GithubApi::new(&http, "token-secret-123", "https://api.github.test")
            .with_retry_base(Duration::ZERO)
            .with_retry_runtime(&runtime);
        let result = api.get_json("/repos/acme/app/pulls/7").unwrap();
        assert_eq!(result["number"], 7);
        assert_eq!(*runtime.sleeps.borrow(), vec![Duration::from_secs(7)]);

        let failed = GithubApi::new(
            &SequenceHttp::new(vec![response(401, &[], "token-secret-123 rejected")]),
            "token-secret-123",
            "https://api.github.test",
        )
        .get_json("/repos/acme/app")
        .unwrap_err();
        assert_eq!(failed.kind, crate::error::GithubErrorKind::Authentication);
        assert!(!failed.message.contains("token-secret-123"));
    }

    #[test]
    fn issue_lifecycle_and_review_methods_use_expected_endpoints_and_payloads() {
        let http = SequenceHttp::new(vec![
            response(201, &[], r#"{"number":9}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{}"#),
            response(200, &[], r#"{"id":11}"#),
            response(200, &[], r#"{"id":12}"#),
        ]);
        let api = GithubApi::new(&http, "token", "https://api.github.test");
        assert_eq!(
            api.create_issue("acme", "app", "标题", "正文", &["bug".into()])
                .unwrap(),
            9
        );
        api.update_issue("acme", "app", 9, Some("新标题"), None, Some("closed"))
            .unwrap();
        api.add_labels("acme", "app", 9, &["triage".into()])
            .unwrap();
        api.remove_label("acme", "app", 9, "triage").unwrap();
        api.add_assignees("acme", "app", 9, &["alice".into()])
            .unwrap();
        api.set_milestone("acme", "app", 9, Some(3)).unwrap();
        api.update_pull_state("acme", "app", 9, "closed").unwrap();
        api.set_pull_draft("acme", "app", 9, false).unwrap();
        let review = api
            .create_review("acme", "app", 9, "LGTM", "COMMENT", vec![])
            .unwrap();
        assert_eq!(review["id"], 11);
        let comment = api
            .create_review_comment("acme", "app", 9, "问题", "abc", "src/lib.rs", 4)
            .unwrap();
        assert_eq!(comment["id"], 12);

        let calls = http.calls.borrow();
        assert_eq!(calls.len(), 10);
        assert_eq!(calls[0].0, "POST");
        assert_eq!(calls[1].0, "PATCH");
        assert_eq!(calls[2].0, "POST");
        assert_eq!(calls[3].0, "DELETE");
        assert_eq!(calls[4].0, "POST");
        assert_eq!(calls[5].0, "PATCH");
        assert_eq!(calls[6].0, "PATCH");
        assert_eq!(calls[7].0, "PATCH");
        assert_eq!(calls[8].0, "POST");
        assert_eq!(calls[9].0, "POST");
        let create: Value = serde_json::from_slice(calls[0].2.as_deref().unwrap()).unwrap();
        assert_eq!(create["title"], "标题");
        assert_eq!(create["labels"][0], "bug");
        let review_body: Value = serde_json::from_slice(calls[8].2.as_deref().unwrap()).unwrap();
        assert_eq!(review_body["event"], "COMMENT");
        let review_comment: Value = serde_json::from_slice(calls[9].2.as_deref().unwrap()).unwrap();
        assert_eq!(review_comment["path"], "src/lib.rs");
        assert_eq!(review_comment["line"], 4);
    }
}
