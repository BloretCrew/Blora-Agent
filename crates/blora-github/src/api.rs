// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::time::Duration;

use serde_json::{Value, json};

use crate::context::{
    FileChange, IssueContext, Note, PullContext, ReactionSite, ReviewAnchorNote, ReviewSummary,
};
use crate::error::{GithubError, Result};
use crate::http::{Http, HttpRequest};

pub struct GithubApi<'a, H> {
    http: &'a H,
    token: String,
    base: String,
    retry_base: Duration,
}

const MAX_PAGES: usize = 20;
const MAX_RETRIES: usize = 3;
const BASE_RETRY_DELAY: Duration = Duration::from_millis(250);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

impl<'a, H: Http> GithubApi<'a, H> {
    pub fn new(http: &'a H, token: impl Into<String>, base: impl Into<String>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            http,
            token: token.into(),
            base,
            retry_base: BASE_RETRY_DELAY,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_retry_base(mut self, delay: Duration) -> Self {
        self.retry_base = delay;
        self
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
                .ok_or_else(|| GithubError::new("GitHub 列表响应不是数组"))?;
            items.extend(values.iter().cloned());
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
                return Err(github_http_error(method, path, &response));
            }
            let limited = rate_limited(&response);
            if attempt < MAX_RETRIES && (retryable(response.status) || limited) {
                attempt += 1;
                let delay = retry_delay(&response, attempt, self.retry_base).min(MAX_RETRY_DELAY);
                std::thread::sleep(delay);
                continue;
            }
            return Err(github_http_error(method, path, &response));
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
    let snippet: String = text.chars().take(300).collect();
    GithubError::new(format!(
        "GitHub API {method} {path} 返回 {}：{snippet}",
        response.status
    ))
}

fn retryable(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

fn rate_limited(response: &crate::http::HttpResponse) -> bool {
    response.status == 429
        || response.header("x-ratelimit-remaining") == Some("0")
        || response.header("retry-after").is_some()
}

fn retry_delay(response: &crate::http::HttpResponse, attempt: usize, base: Duration) -> Duration {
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
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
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
}
