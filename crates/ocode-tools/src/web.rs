use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use ocode_config::{
    FetchExtractor, SearchProvider as ConfiguredSearchProvider, WebConfig, WebRenderer,
};
use ocode_core::{OcodeError, Result, ToolCall, ToolResult, ToolSpec};
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::tools::{approval_outcome, arg_str, error_result, opt_u64};
use crate::{ApprovalRequest, Tool, ToolContext, ToolRegistry};

const MAX_REDIRECTS: usize = 5;
const DEFAULT_MAX_RESULTS: usize = 5;
const MAX_PARSE_ELEMENTS: usize = 50_000;
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const TAVILY_ENDPOINT: &str = "https://api.tavily.com/search";
const EXA_ENDPOINT: &str = "https://api.exa.ai/search";
const BING_ENDPOINT: &str = "https://www.bing.com/search";
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36";
pub const UNTRUSTED_START: &str = "<<<UNTRUSTED WEB DATA>>>";
pub const UNTRUSTED_END: &str = "<<<END UNTRUSTED WEB DATA>>>";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPage {
    pub url: String,
    pub title: Option<String>,
    pub markdown: String,
    pub truncated: bool,
    pub html: bool,
}

#[async_trait]
pub trait SearchProvider: Send + Sync {
    async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>>;
}

pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_v4(mapped);
            }
            is_blocked_v6(v6)
        }
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
    ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local() || cgnat
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    let link_local = (segments[0] & 0xffc0) == 0xfe80;
    let unique_local = (segments[0] & 0xfe00) == 0xfc00;
    ip.is_loopback() || ip.is_unspecified() || link_local || unique_local
}

pub fn validate_url(raw: &str, block_private: bool) -> Result<Url> {
    let url = Url::parse(raw)
        .map_err(|error| OcodeError::Invalid(format!("invalid URL {raw:?}: {error}")))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(OcodeError::Invalid(format!(
            "URL scheme {:?} is not allowed, use http or https",
            url.scheme()
        )));
    }
    let Some(host) = url.host() else {
        return Err(OcodeError::Invalid(format!("URL {raw:?} has no host")));
    };
    if block_private && host_is_blocked(&host) {
        return Err(OcodeError::Invalid(format!(
            "URL host {} is blocked by the private address policy",
            host_label(&host)
        )));
    }
    Ok(url)
}

fn host_is_blocked(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => is_blocked_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_blocked_ip(IpAddr::V6(*ip)),
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost")
        }
    }
}

fn host_label(host: &Host<&str>) -> String {
    match host {
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
        Host::Domain(domain) => (*domain).to_owned(),
    }
}

fn redirect_policy(block_private: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        match check_redirect_target(attempt.url(), block_private) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    })
}

fn check_redirect_target(target: &Url, block_private: bool) -> std::result::Result<(), String> {
    if target.scheme() != "http" && target.scheme() != "https" {
        return Err(format!(
            "redirect to unsupported scheme {:?}",
            target.scheme()
        ));
    }
    if block_private {
        if let Some(host) = target.host() {
            if host_is_blocked(&host) {
                return Err(format!("redirect to blocked host {}", host_label(&host)));
            }
        } else {
            return Err("redirect target has no host".to_owned());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebEndpoints {
    pub brave: String,
    pub tavily: String,
    pub exa: String,
    pub bing: String,
}

impl Default for WebEndpoints {
    fn default() -> Self {
        Self {
            brave: BRAVE_ENDPOINT.to_owned(),
            tavily: TAVILY_ENDPOINT.to_owned(),
            exa: EXA_ENDPOINT.to_owned(),
            bing: BING_ENDPOINT.to_owned(),
        }
    }
}

pub struct WebClient {
    config: WebConfig,
    endpoints: WebEndpoints,
    client: OnceLock<std::result::Result<reqwest::Client, String>>,
}

impl WebClient {
    pub fn new(config: WebConfig) -> Self {
        Self::with_endpoints(config, WebEndpoints::default())
    }

    pub fn with_endpoints(config: WebConfig, endpoints: WebEndpoints) -> Self {
        Self {
            config,
            endpoints,
            client: OnceLock::new(),
        }
    }

    pub fn config(&self) -> &WebConfig {
        &self.config
    }

    pub fn cloud_endpoint(&self) -> Result<Option<Url>> {
        let raw = match self.config.search_provider {
            ConfiguredSearchProvider::Searxng => return Ok(None),
            ConfiguredSearchProvider::Brave => &self.endpoints.brave,
            ConfiguredSearchProvider::Tavily => &self.endpoints.tavily,
            ConfiguredSearchProvider::Exa => &self.endpoints.exa,
        };
        let url = Url::parse(raw).map_err(|error| {
            OcodeError::Config(format!("invalid search endpoint {raw:?}: {error}"))
        })?;
        if url.host_str().is_none() {
            return Err(OcodeError::Config(format!(
                "search endpoint {raw:?} has no host"
            )));
        }
        Ok(Some(url))
    }

    fn http(&self) -> Result<&reqwest::Client> {
        let entry = self
            .client
            .get_or_init(|| build_http_client(&self.config).map_err(|error| error.to_string()));
        match entry {
            Ok(client) => Ok(client),
            Err(message) => Err(OcodeError::Tool(message.clone())),
        }
    }

    pub async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
        let client = self.http()?.clone();
        let primary: Result<Vec<SearchHit>> = match self.config.search_provider {
            ConfiguredSearchProvider::Searxng => {
                let provider = SearxngProvider {
                    client: client.clone(),
                    base_url: self.config.searxng_url.clone(),
                };
                return match provider.search(query, max_results).await {
                    Ok(hits) if !hits.is_empty() => Ok(hits),
                    _ => self.search_with_bing(&client, query, max_results).await,
                };
            }
            ConfiguredSearchProvider::Brave => match read_api_key(&self.config) {
                Ok(api_key) => {
                    let provider = BraveProvider {
                        client: client.clone(),
                        endpoint: self.endpoints.brave.clone(),
                        api_key,
                    };
                    provider.search(query, max_results).await
                }
                Err(error) => Err(error),
            },
            ConfiguredSearchProvider::Tavily => match read_api_key(&self.config) {
                Ok(api_key) => {
                    let provider = TavilyProvider {
                        client: client.clone(),
                        endpoint: self.endpoints.tavily.clone(),
                        api_key,
                    };
                    provider.search(query, max_results).await
                }
                Err(error) => Err(error),
            },
            ConfiguredSearchProvider::Exa => match read_api_key(&self.config) {
                Ok(api_key) => {
                    let provider = ExaProvider {
                        client: client.clone(),
                        endpoint: self.endpoints.exa.clone(),
                        api_key,
                    };
                    provider.search(query, max_results).await
                }
                Err(error) => Err(error),
            },
        };
        primary
    }

    async fn search_with_bing(
        &self,
        client: &reqwest::Client,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchHit>> {
        let request = bing_request(&self.endpoints.bing, query)?;
        let body = send_planned(client, &request).await?;
        parse_bing_html(&body, max_results)
    }

    pub async fn fetch(&self, url: &str, max_bytes: Option<usize>) -> Result<FetchedPage> {
        let parsed = validate_url(url, self.config.block_private_ips)?;
        match self.config.renderer {
            WebRenderer::Moli => return self.fetch_with_moli(url, max_bytes).await,
            WebRenderer::Blood => return self.fetch_with_blood(url, max_bytes).await,
            WebRenderer::Http => return self.fetch_http(parsed, url, max_bytes).await,
            WebRenderer::Auto => {}
        }
        let page = self.fetch_http(parsed, url, max_bytes).await;
        let (mut best, http_error) = match page {
            Ok(page) if !needs_render(&page) => return Ok(page),
            Ok(page) => (Some(page), None),
            Err(error) => (None, Some(error)),
        };
        if let Ok(page) = self.fetch_with_curl(url, max_bytes).await {
            let is_useful = page.markdown.trim().chars().count() >= MIN_RENDERED_CHARS
                && best
                    .as_ref()
                    .is_none_or(|current| page.markdown.len() > current.markdown.len());
            if is_useful {
                best = Some(page);
            }
        }
        if let Some(page) = best
            .as_ref()
            .filter(|page| page.markdown.chars().count() >= MIN_RENDER_CHARS)
        {
            return Ok(page.clone());
        }
        match self.render_externally(url, max_bytes, best.clone()).await {
            Ok(page) => Ok(page),
            Err(_) => best.ok_or_else(|| {
                http_error.unwrap_or_else(|| OcodeError::Tool(format!("no way to fetch {url}")))
            }),
        }
    }

    async fn fetch_with_curl(&self, url: &str, max_bytes: Option<usize>) -> Result<FetchedPage> {
        let mut command = tokio::process::Command::new(&self.config.curl_bin);
        command
            .arg("--impersonate")
            .arg(&self.config.curl_profile)
            .args(["--fail", "--silent", "--show-error", "--compressed"])
            .arg("--max-filesize")
            .arg(self.config.fetch_max_bytes.to_string())
            .args(["--write-out", "\n%{url_effective}"]);
        if self.config.block_private_ips {
            command.args(["--max-redirs", "0"]);
        } else {
            command.arg("--location");
        }
        let output = tokio::time::timeout(
            Duration::from_millis(self.config.fetch_timeout_ms.max(1)),
            command.arg(url).stdin(std::process::Stdio::null()).output(),
        )
        .await
        .map_err(|_| {
            OcodeError::Tool(format!("{} timed out fetching {url}", self.config.curl_bin))
        })?
        .map_err(|error| {
            OcodeError::Tool(format!(
                "{} could not fetch {url}: {error}",
                self.config.curl_bin
            ))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(OcodeError::Tool(format!(
                "{} failed for {url}: {}",
                self.config.curl_bin,
                stderr.trim()
            )));
        }
        let raw = output.stdout;
        let split = raw.iter().rposition(|byte| *byte == b'\n');
        let (body, final_url) = match split {
            Some(index) if raw[index + 1..].starts_with(b"http") => (
                &raw[..index],
                String::from_utf8_lossy(&raw[index + 1..]).trim().to_owned(),
            ),
            _ => (raw.as_slice(), url.to_owned()),
        };
        let text = String::from_utf8_lossy(body);
        let content_type = "";
        let html = is_html_content(content_type, &text);
        let (title, mut markdown) =
            extract_page(&text, content_type, &final_url, self.config.fetch_extractor)?;
        let mut truncated = false;
        if let Some(limit) = max_bytes {
            let (capped, cut) = cap_text(&markdown, limit);
            markdown = capped;
            truncated = cut;
        }
        Ok(FetchedPage {
            url: final_url,
            title,
            markdown,
            truncated,
            html,
        })
    }

    async fn render_externally(
        &self,
        url: &str,
        max_bytes: Option<usize>,
        baseline: Option<FetchedPage>,
    ) -> Result<FetchedPage> {
        let (blood, moli) = tokio::join!(
            self.fetch_with_blood(url, max_bytes),
            self.fetch_with_moli(url, max_bytes)
        );
        let baseline_len = baseline.as_ref().map_or(0, |page| page.markdown.len());
        let mut best: Option<FetchedPage> = None;
        let mut last_error = OcodeError::Tool(format!("no external renderer could fetch {url}"));
        for rendered in [blood, moli] {
            match rendered {
                Ok(page) if page.markdown.trim().chars().count() < MIN_RENDERED_CHARS => {
                    last_error =
                        OcodeError::Tool(format!("renderer returned too little content for {url}"));
                }
                Ok(page) if page.markdown.len() <= baseline_len => {}
                Ok(page) => {
                    if best
                        .as_ref()
                        .is_none_or(|current| page.markdown.len() > current.markdown.len())
                    {
                        best = Some(page);
                    }
                }
                Err(error) => last_error = error,
            }
        }
        best.ok_or(last_error)
    }

    async fn fetch_with_moli(&self, url: &str, max_bytes: Option<usize>) -> Result<FetchedPage> {
        let args = ["fetch", "--dump", "markdown", "--wait", "done", url];
        self.fetch_with_renderer(&self.config.moli_bin, &args, url, max_bytes)
            .await
    }

    async fn fetch_with_blood(&self, url: &str, max_bytes: Option<usize>) -> Result<FetchedPage> {
        let args = ["markdown", url];
        self.fetch_with_renderer(&self.config.blood_bin, &args, url, max_bytes)
            .await
    }

    async fn fetch_with_renderer(
        &self,
        binary: &str,
        args: &[&str],
        url: &str,
        max_bytes: Option<usize>,
    ) -> Result<FetchedPage> {
        let limit = max_bytes
            .unwrap_or(self.config.fetch_max_bytes)
            .min(self.config.fetch_max_bytes);
        let output = tokio::time::timeout(
            Duration::from_millis(self.config.fetch_timeout_ms.max(1)),
            tokio::process::Command::new(binary)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output(),
        )
        .await
        .map_err(|_| OcodeError::Tool(format!("{binary} timed out fetching {url}")))?
        .map_err(|error| OcodeError::Tool(format!("{binary} could not render {url}: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(OcodeError::Tool(format!(
                "{binary} exited with {} for {url}: {}",
                output.status,
                stderr.trim()
            )));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let (body, truncated) = cap_text(&text, limit);
        Ok(FetchedPage {
            url: url.to_owned(),
            title: None,
            markdown: strip_ansi(&body).trim().to_owned(),
            truncated,
            html: false,
        })
    }

    async fn fetch_http(
        &self,
        parsed: Url,
        url: &str,
        max_bytes: Option<usize>,
    ) -> Result<FetchedPage> {
        let response = self
            .http()?
            .get(parsed)
            .header("accept", "*/*")
            .header("accept-language", "en-US,en;q=0.9")
            .header("user-agent", BROWSER_USER_AGENT)
            .send()
            .await
            .map_err(|error| OcodeError::Tool(format!("request to {url} failed: {error}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(OcodeError::Tool(format!(
                "request to {url} returned status {status}"
            )));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase())
            .unwrap_or_default();
        let final_url = response.url().to_string();
        let (body, mut truncated) = read_body_capped(response, self.config.fetch_max_bytes).await?;
        let text = String::from_utf8_lossy(&body);
        let html = is_html_content(&content_type, &text);
        let (title, mut markdown) = extract_page(
            &text,
            &content_type,
            &final_url,
            self.config.fetch_extractor,
        )?;
        if let Some(limit) = max_bytes {
            let (capped, cut) = cap_text(&markdown, limit);
            markdown = capped;
            truncated |= cut;
        }
        Ok(FetchedPage {
            url: final_url,
            title,
            markdown,
            truncated,
            html,
        })
    }
}

// Under this many extracted characters an HTML page is usually a partial
// extraction or a JS shell, so auto spends a renderer on it instead.
const MIN_RENDER_CHARS: usize = 6_000;
const MIN_RENDERED_CHARS: usize = 500;

fn needs_render(page: &FetchedPage) -> bool {
    page.html && page.markdown.chars().count() < MIN_RENDER_CHARS
}

fn cap_text(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

fn build_http_client(config: &WebConfig) -> Result<reqwest::Client> {
    let timeout_ms = config.fetch_timeout_ms.max(1);
    reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(redirect_policy(config.block_private_ips))
        .build()
        .map_err(|error| OcodeError::Tool(format!("failed to build HTTP client: {error}")))
}

async fn read_body_capped(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<(Vec<u8>, bool)> {
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| OcodeError::Tool(format!("failed to read response body: {error}")))?
    {
        if chunk.is_empty() {
            continue;
        }
        if body.len() >= limit {
            truncated = true;
            break;
        }
        let remaining = limit - body.len();
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, truncated))
}

pub fn wrap_untrusted(markdown: &str) -> String {
    format!("{UNTRUSTED_START}\n{markdown}\n{UNTRUSTED_END}")
}

fn read_api_key(config: &WebConfig) -> Result<String> {
    let name = config
        .api_key_env
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OcodeError::Config("web.api_key_env is not configured".into()))?;
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) => Err(OcodeError::Config(format!(
            "environment variable {name} is empty"
        ))),
        Err(_) => Err(OcodeError::Config(format!(
            "environment variable {name} is not set"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedRequest {
    method: reqwest::Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

fn build_get(
    base: &str,
    mut query: Vec<(&str, String)>,
    headers: Vec<(&str, &str)>,
) -> Result<PlannedRequest> {
    let base_url = Url::parse(base)
        .map_err(|error| OcodeError::Invalid(format!("invalid request URL {base:?}: {error}")))?;
    let mut url = base_url;
    {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query.drain(..) {
            pairs.append_pair(key, &value);
        }
    }
    Ok(PlannedRequest {
        method: reqwest::Method::GET,
        url: url.to_string(),
        headers: headers
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        body: None,
    })
}

fn build_post(
    url: &str,
    key_header: Option<(&str, &str)>,
    body: serde_json::Value,
) -> Result<PlannedRequest> {
    let parsed = Url::parse(url)
        .map_err(|error| OcodeError::Invalid(format!("invalid request URL {url:?}: {error}")))?;
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    if let Some((name, value)) = key_header {
        headers.push((name.to_owned(), value.to_owned()));
    }
    Ok(PlannedRequest {
        method: reqwest::Method::POST,
        url: parsed.to_string(),
        headers,
        body: Some(body.to_string()),
    })
}

fn searxng_request(base_url: &str, query: &str) -> Result<PlannedRequest> {
    let endpoint = format!("{}/search", base_url.trim_end_matches('/'));
    build_get(
        &endpoint,
        vec![("q", query.to_owned()), ("format", "json".to_owned())],
        vec![("accept", "application/json")],
    )
}

fn parse_searxng(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        results: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        content: Option<String>,
    }
    let parsed: Response = serde_json::from_str(body)
        .map_err(|error| OcodeError::Tool(format!("invalid searxng response: {error}")))?;
    let hits = parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let url = item.url.unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            Some(SearchHit {
                title: item.title.unwrap_or_default(),
                url,
                snippet: item.content.unwrap_or_default(),
            })
        })
        .collect();
    Ok(truncate_hits(hits, max_results))
}

fn brave_request(
    endpoint: &str,
    query: &str,
    max_results: usize,
    api_key: &str,
) -> Result<PlannedRequest> {
    build_get(
        endpoint,
        vec![("q", query.to_owned()), ("count", max_results.to_string())],
        vec![
            ("accept", "application/json"),
            ("x-subscription-token", api_key),
        ],
    )
}

fn parse_brave(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        web: Option<Web>,
    }
    #[derive(Deserialize)]
    struct Web {
        #[serde(default)]
        results: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        description: Option<String>,
    }
    let parsed: Response = serde_json::from_str(body)
        .map_err(|error| OcodeError::Tool(format!("invalid brave response: {error}")))?;
    let hits = parsed
        .web
        .map(|web| web.results)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| {
            let url = item.url.unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            Some(SearchHit {
                title: item.title.unwrap_or_default(),
                url,
                snippet: item.description.unwrap_or_default(),
            })
        })
        .collect();
    Ok(truncate_hits(hits, max_results))
}

fn tavily_request(
    endpoint: &str,
    query: &str,
    max_results: usize,
    api_key: &str,
) -> Result<PlannedRequest> {
    let body = serde_json::json!({
        "api_key": api_key,
        "query": query,
        "max_results": max_results,
    });
    build_post(endpoint, None, body)
}

fn parse_tavily(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        results: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        content: Option<String>,
    }
    let parsed: Response = serde_json::from_str(body)
        .map_err(|error| OcodeError::Tool(format!("invalid tavily response: {error}")))?;
    let hits = parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let url = item.url.unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            Some(SearchHit {
                title: item.title.unwrap_or_default(),
                url,
                snippet: item.content.unwrap_or_default(),
            })
        })
        .collect();
    Ok(truncate_hits(hits, max_results))
}

fn exa_request(
    endpoint: &str,
    query: &str,
    max_results: usize,
    api_key: &str,
) -> Result<PlannedRequest> {
    let body = serde_json::json!({
        "query": query,
        "numResults": max_results,
    });
    build_post(endpoint, Some(("x-api-key", api_key)), body)
}

fn parse_exa(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        results: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        text: Option<String>,
    }
    let parsed: Response = serde_json::from_str(body)
        .map_err(|error| OcodeError::Tool(format!("invalid exa response: {error}")))?;
    let hits = parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let url = item.url.unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            Some(SearchHit {
                title: item.title.unwrap_or_default(),
                url,
                snippet: item.text.unwrap_or_default(),
            })
        })
        .collect();
    Ok(truncate_hits(hits, max_results))
}

fn truncate_hits(mut hits: Vec<SearchHit>, max_results: usize) -> Vec<SearchHit> {
    hits.truncate(max_results);
    hits
}

async fn send_planned(client: &reqwest::Client, request: &PlannedRequest) -> Result<String> {
    let mut builder = client.request(request.method.clone(), &request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if let Some(body) = &request.body {
        builder = builder.body(body.clone());
    }
    let response = builder
        .send()
        .await
        .map_err(|error| OcodeError::Tool(format!("request to {} failed: {error}", request.url)))?;
    let status = response.status();
    if !status.is_success() {
        return Err(OcodeError::Tool(format!(
            "request to {} returned status {status}",
            request.url
        )));
    }
    response
        .text()
        .await
        .map_err(|error| OcodeError::Tool(format!("failed to read response body: {error}")))
}

fn bing_request(endpoint: &str, query: &str) -> Result<PlannedRequest> {
    build_get(
        endpoint,
        vec![("q", query.to_owned())],
        vec![
            ("accept", "text/html"),
            ("accept-language", "en-US,en;q=0.9"),
            ("user-agent", BROWSER_USER_AGENT),
        ],
    )
}

fn parse_bing_html(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let block_re = Regex::new(r#"(?s)<li class="b_algo".*?</li>"#)
        .map_err(|error| OcodeError::Internal(error.to_string()))?;
    let link_re = Regex::new(r#"(?s)<h2[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
        .map_err(|error| OcodeError::Internal(error.to_string()))?;
    let snippet_re = Regex::new(r#"(?s)<p[^>]*>(.*?)</p>"#)
        .map_err(|error| OcodeError::Internal(error.to_string()))?;
    let tag_re = Regex::new(r"<[^>]+>").map_err(|error| OcodeError::Internal(error.to_string()))?;
    let mut hits = Vec::new();
    for block in block_re.find_iter(body) {
        let text = block.as_str();
        let Some(link) = link_re.captures(text) else {
            continue;
        };
        let raw_url = html_unescape(link.get(1).map_or("", |capture| capture.as_str()));
        let url = decode_bing_url(&raw_url);
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        let title = clean_html_text(link.get(2).map_or("", |capture| capture.as_str()), &tag_re);
        let snippet = snippet_re
            .captures(text)
            .map(|captures| {
                clean_html_text(
                    captures.get(1).map_or("", |capture| capture.as_str()),
                    &tag_re,
                )
            })
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url,
            snippet,
        });
        if hits.len() >= max_results {
            break;
        }
    }
    Ok(hits)
}

fn clean_html_text(raw: &str, tag_re: &Regex) -> String {
    let stripped = tag_re.replace_all(raw, "");
    html_unescape(&stripped)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn html_unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

fn decode_bing_url(url: &str) -> String {
    if !url.contains("bing.com/ck/a") {
        return url.to_owned();
    }
    let Ok(parsed) = Url::parse(url) else {
        return url.to_owned();
    };
    let encoded = parsed
        .query_pairs()
        .find(|(key, _)| key == "u")
        .map(|(_, value)| value.into_owned());
    let Some(payload) = encoded
        .as_deref()
        .and_then(|value| value.strip_prefix("a1"))
    else {
        return url.to_owned();
    };
    match base64url_decode(payload) {
        Some(decoded) if decoded.starts_with("http") => decoded,
        _ => url.to_owned(),
    }
}

fn base64url_decode(input: &str) -> Option<String> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut accumulator: u32 = 0;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buffer.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    String::from_utf8(buffer).ok()
}

struct SearxngProvider {
    client: reqwest::Client,
    base_url: String,
}

#[async_trait]
impl SearchProvider for SearxngProvider {
    async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
        let request = searxng_request(&self.base_url, query)?;
        let body = send_planned(&self.client, &request).await?;
        parse_searxng(&body, max_results)
    }
}

struct BraveProvider {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
}

#[async_trait]
impl SearchProvider for BraveProvider {
    async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
        let request = brave_request(&self.endpoint, query, max_results, &self.api_key)?;
        let body = send_planned(&self.client, &request).await?;
        parse_brave(&body, max_results)
    }
}

struct TavilyProvider {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
}

#[async_trait]
impl SearchProvider for TavilyProvider {
    async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
        let request = tavily_request(&self.endpoint, query, max_results, &self.api_key)?;
        let body = send_planned(&self.client, &request).await?;
        parse_tavily(&body, max_results)
    }
}

struct ExaProvider {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
}

#[async_trait]
impl SearchProvider for ExaProvider {
    async fn search(&self, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
        let request = exa_request(&self.endpoint, query, max_results, &self.api_key)?;
        let body = send_planned(&self.client, &request).await?;
        parse_exa(&body, max_results)
    }
}

fn strip_script_and_style(html: &str) -> String {
    let mut current = html.to_owned();
    for pattern in [
        r"(?is)<script\b[^>]*>.*?</script\s*>",
        r"(?is)<style\b[^>]*>.*?</style\s*>",
    ] {
        if let Ok(regex) = regex::Regex::new(pattern) {
            current = regex.replace_all(&current, " ").into_owned();
        }
    }
    current
}

fn extract_page(
    text: &str,
    content_type: &str,
    url: &str,
    extractor: FetchExtractor,
) -> Result<(Option<String>, String)> {
    if is_html_content(content_type, text) {
        let cleaned = strip_script_and_style(text);
        let (title, markdown) = extract_markdown(&cleaned, url, extractor)?;
        return Ok((title, sanitize_markdown(&markdown)));
    }
    if is_text_content(content_type) {
        return Ok((None, strip_ansi(text).trim().to_owned()));
    }
    Err(OcodeError::Tool(format!(
        "unsupported content type {}; web_fetch reads HTML, text, and JSON responses",
        if content_type.is_empty() {
            "unknown"
        } else {
            content_type
        }
    )))
}

fn is_html_content(content_type: &str, text: &str) -> bool {
    if content_type.contains("html") {
        return true;
    }
    if !content_type.is_empty() && !is_text_content(content_type) {
        return false;
    }
    let head: String = text
        .trim_start()
        .chars()
        .take(1024)
        .collect::<String>()
        .to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<html")
}

fn is_text_content(content_type: &str) -> bool {
    content_type.is_empty()
        || content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("x-www-form-urlencoded")
}

fn sanitize_markdown(markdown: &str) -> String {
    strip_script_and_style(&strip_ansi(markdown))
}

fn strip_ansi(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                let mut escaped = false;
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                    if escaped && next == '\\' {
                        break;
                    }
                    escaped = next == '\u{1b}';
                }
            }
            _ => {}
        }
    }
    result
}

fn extract_markdown(
    html: &str,
    url: &str,
    extractor: FetchExtractor,
) -> Result<(Option<String>, String)> {
    let primary = match extractor {
        FetchExtractor::Legible => extract_with_legible(html, url),
        FetchExtractor::DomSmoothie => extract_with_dom_smoothie(html, url),
    };
    if let Some(found) = primary {
        return Ok(found);
    }
    match extract_with_html_to_markdown(html) {
        Some((_, markdown)) => Ok((None, markdown)),
        None => Err(OcodeError::Tool(
            "failed to extract readable content from the page".into(),
        )),
    }
}

fn extract_with_legible(html: &str, url: &str) -> Option<(Option<String>, String)> {
    let options = legible::Options::new().max_elems_to_parse(MAX_PARSE_ELEMENTS);
    let article = legible::parse(html, Some(url), Some(options)).ok()?;
    let markdown = article.markdown_content.trim().to_owned();
    if markdown.is_empty() {
        return None;
    }
    let title = Some(article.title).filter(|title| !title.trim().is_empty());
    Some((title, markdown))
}

fn extract_with_dom_smoothie(html: &str, url: &str) -> Option<(Option<String>, String)> {
    let config = dom_smoothie::Config {
        text_mode: dom_smoothie::TextMode::Markdown,
        ..dom_smoothie::Config::default()
    };
    let mut readability = dom_smoothie::Readability::new(html, Some(url), Some(config)).ok()?;
    let article = readability.parse().ok()?;
    let markdown = article.text_content.trim().to_owned();
    if markdown.is_empty() {
        return None;
    }
    let title = Some(article.title).filter(|title| !title.trim().is_empty());
    Some((title, markdown))
}

fn extract_with_html_to_markdown(html: &str) -> Option<(Option<String>, String)> {
    let mut options = html_to_markdown_rs::ConversionOptions::default();
    options.preprocessing.preset = html_to_markdown_rs::PreprocessingPreset::Aggressive;
    let result = html_to_markdown_rs::convert(html, Some(options)).ok()?;
    let markdown = result.content?.trim().to_owned();
    if markdown.is_empty() {
        return None;
    }
    Some((None, markdown))
}

pub fn register_web_tools(registry: &mut ToolRegistry) {
    registry.register(Box::new(WebSearchTool));
    registry.register(Box::new(WebFetchTool::new()));
}

struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_search".into(),
            description: "Search the web through the configured search provider.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "max_results": {"type": "integer", "minimum": 1}
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let query = match arg_str(call, "query") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let max_results = match opt_u64(call, "max_results") {
            Ok(Some(value)) => usize::try_from(value).unwrap_or(usize::MAX),
            Ok(None) => DEFAULT_MAX_RESULTS,
            Err(error) => return Ok(error_result(call, error)),
        };
        if !ctx.config.web.enabled {
            return Ok(error_result(call, "web tools are disabled in config"));
        }
        let client = WebClient::new(ctx.config.web.clone());
        match client.cloud_endpoint() {
            Ok(Some(endpoint)) => {
                let host = endpoint.host_str().unwrap_or_default().to_owned();
                if let Some(denied) = authorize_domain(ctx, call, &host).await {
                    return Ok(denied);
                }
            }
            Ok(None) => {}
            Err(error) => return Ok(error_result(call, error.to_string())),
        }
        match client.search(&query, max_results).await {
            Ok(hits) => match serde_json::to_string(&hits) {
                Ok(body) => Ok(ToolResult::ok(call.id.clone(), body)),
                Err(error) => Ok(error_result(
                    call,
                    format!("failed to encode hits: {error}"),
                )),
            },
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

const FETCH_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct FetchCache {
    entries: std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, FetchedPage)>>,
}

impl FetchCache {
    fn get(&self, url: &str) -> Option<FetchedPage> {
        let entries = self.entries.lock().ok()?;
        let (stored_at, page) = entries.get(url)?;
        if stored_at.elapsed() > FETCH_CACHE_TTL {
            return None;
        }
        Some(page.clone())
    }

    fn insert(&self, url: String, page: FetchedPage) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(url, (std::time::Instant::now(), page));
        }
    }
}

struct WebFetchTool {
    cache: Arc<FetchCache>,
}

impl WebFetchTool {
    fn new() -> Self {
        Self {
            cache: Arc::new(FetchCache::default()),
        }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_fetch".into(),
            description: "Fetch a URL and return its readable content as untrusted text: HTML is extracted to Markdown, JSON, plain text, and XML are returned as-is, and compressed responses are decoded."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "max_bytes": {"type": "integer", "minimum": 1}
                },
                "required": ["url"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let url = match arg_str(call, "url") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let max_bytes = match opt_u64(call, "max_bytes") {
            Ok(Some(value)) => Some(usize::try_from(value).unwrap_or(usize::MAX)),
            Ok(None) => None,
            Err(error) => return Ok(error_result(call, error)),
        };
        if !ctx.config.web.enabled {
            return Ok(error_result(call, "web tools are disabled in config"));
        }
        let parsed = match validate_url(&url, ctx.config.web.block_private_ips) {
            Ok(parsed) => parsed,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        let host = match parsed.host_str() {
            Some(host) => host.to_owned(),
            None => return Ok(error_result(call, "URL has no host")),
        };
        if let Some(page) = self.cache.get(&url) {
            return Ok(ToolResult::ok(
                call.id.clone(),
                render_page(page, max_bytes),
            ));
        }
        if let Some(denied) = authorize_domain(ctx, call, &host).await {
            return Ok(denied);
        }
        let client = WebClient::new(ctx.config.web.clone());
        match client.fetch(&url, None).await {
            Ok(page) => {
                let content = render_page(page.clone(), max_bytes);
                self.cache.insert(url, page);
                Ok(ToolResult::ok(call.id.clone(), content))
            }
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn render_page(page: FetchedPage, max_bytes: Option<usize>) -> String {
    let mut markdown = page.markdown;
    let mut truncated = page.truncated;
    if let Some(limit) = max_bytes {
        let (capped, cut) = cap_text(&markdown, limit);
        markdown = capped;
        truncated |= cut;
    }
    if truncated {
        markdown.push_str(&format!(
            "\n\n[truncated at {} bytes; call web_fetch with a larger max_bytes to read more]",
            markdown.len()
        ));
    }
    wrap_untrusted(&markdown)
}

async fn authorize_domain(ctx: &ToolContext, call: &ToolCall, domain: &str) -> Option<ToolResult> {
    match ctx
        .policy
        .check_web_access_for(&call.name, domain, &ctx.config.web.allow_domains)
    {
        ocode_policy::PolicyDecision::Allow => None,
        ocode_policy::PolicyDecision::Deny(reason) => {
            Some(error_result(call, format!("policy denied: {reason}")))
        }
        ocode_policy::PolicyDecision::Ask(category, reason) => {
            let decision = ctx
                .approval
                .request(ApprovalRequest {
                    category,
                    description: reason.clone(),
                    command: None,
                    tool: call.name.clone(),
                    subject: domain.to_owned(),
                })
                .await;
            approval_outcome(ctx, call, decision, &reason, Some(domain))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use ocode_config::Config;
    use ocode_core::{ApprovalCategory, ApprovalDecision};
    use ocode_exec::Executor;
    use ocode_policy::PolicyEngine;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::{ApprovalBroker, TodoStore};

    struct FakeApproval {
        decision: ApprovalDecision,
        requests: Mutex<Vec<ApprovalRequest>>,
    }

    impl FakeApproval {
        fn new(decision: ApprovalDecision) -> Self {
            Self {
                decision,
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<ApprovalRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl ApprovalBroker for FakeApproval {
        async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
            self.requests.lock().unwrap().push(request);
            self.decision
        }
    }

    fn context(workspace: &Path, config: Config, approval: Arc<dyn ApprovalBroker>) -> ToolContext {
        let policy = Arc::new(PolicyEngine::new(
            config.policy.clone(),
            workspace.to_path_buf(),
            config.secret_env_keys(),
        ));
        let executor = Arc::new(Executor::new(
            config.optimization.rtk_enabled,
            config.optimization.rtk_bin.clone(),
            config.optimization.rtk_skip_cmds.clone(),
            config.secret_env_keys(),
        ));
        ToolContext {
            workspace_root: workspace.to_path_buf(),
            project_root: workspace.to_path_buf(),
            config: Arc::new(config),
            policy,
            executor,
            approval,
            taste: None,
            todos: Arc::new(TodoStore::new()),
        }
    }

    fn call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "call-web".into(),
            name: name.into(),
            input,
        }
    }

    async fn spawn_http_server(
        responses: Vec<(u16, String, String)>,
    ) -> (String, tokio::task::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut count = 0;
            for (status, content_type, body) in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = vec![0u8; 8192];
                let _ = stream.read(&mut buffer).await;
                count += 1;
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
            count
        });
        (format!("http://127.0.0.1:{}", address.port()), handle)
    }

    fn local_config(base_url: &str) -> Config {
        let mut config = Config::default();
        config.optimization.rtk_enabled = false;
        config.web.enabled = true;
        config.web.renderer = WebRenderer::Http;
        config.web.moli_bin = "/nonexistent/moli-binary".into();
        config.web.blood_bin = "/nonexistent/blood-browser".into();
        config.web.curl_bin = "/nonexistent/curl-impersonate".into();
        config.web.block_private_ips = false;
        config.web.searxng_url = base_url.to_owned();
        config.web.allow_domains = vec!["127.0.0.1".into()];
        config
    }

    #[test]
    fn blocked_ips_cover_loopback_private_link_local_and_cgnat() {
        for raw in [
            "127.0.0.1",
            "127.255.0.5",
            "0.0.0.0",
            "169.254.169.254",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.10",
            "100.64.0.1",
            "100.127.255.254",
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(is_blocked_ip(ip), "{raw} should be blocked");
        }
        for raw in [
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "::ffff:192.168.0.1",
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(is_blocked_ip(ip), "{raw} should be blocked");
        }
    }

    #[test]
    fn public_ips_are_not_blocked() {
        for raw in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.255.255",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(!is_blocked_ip(ip), "{raw} should not be blocked");
        }
    }

    #[test]
    fn validate_url_rejects_bad_schemes_hosts_and_private_targets() {
        assert!(validate_url("https://example.com/page", true).is_ok());
        assert!(validate_url("http://example.com", true).is_ok());
        assert!(validate_url("ftp://example.com/file", true).is_err());
        assert!(validate_url("file:///etc/passwd", true).is_err());
        assert!(validate_url("http://", true).is_err());
        assert!(validate_url("http://localhost:8080", true).is_err());
        assert!(validate_url("http://api.localhost/", true).is_err());
        assert!(validate_url("http://127.0.0.1/", true).is_err());
        assert!(validate_url("http://[::1]/", true).is_err());
        assert!(validate_url("http://169.254.169.254/latest", true).is_err());
        assert!(validate_url("http://127.0.0.1/", false).is_ok());
        assert!(validate_url("http://localhost/", false).is_ok());
    }

    #[test]
    fn redirect_guard_caps_hops_and_blocks_private_targets() {
        assert_eq!(MAX_REDIRECTS, 5);
        let private = Url::parse("http://169.254.169.254/latest/meta-data").unwrap();
        assert!(check_redirect_target(&private, true).is_err());
        assert!(check_redirect_target(&private, false).is_ok());
        let localhost = Url::parse("http://localhost/admin").unwrap();
        assert!(check_redirect_target(&localhost, true).is_err());
        let public = Url::parse("https://docs.rs/reqwest").unwrap();
        assert!(check_redirect_target(&public, true).is_ok());
        let file = Url::parse("file:///etc/passwd").unwrap();
        assert!(check_redirect_target(&file, true).is_err());
    }

    #[test]
    fn searxng_request_encodes_query_and_parser_maps_results() {
        let request = searxng_request("http://search.test/", "rust web search").unwrap();
        assert_eq!(request.method, reqwest::Method::GET);
        assert!(request.url.starts_with("http://search.test/search?"));
        assert!(request.url.contains("format=json"));
        assert!(request.url.contains("q=rust+web+search"));
        let fixture = r#"{"results":[
            {"title":"Rust","url":"https://www.rust-lang.org","content":"Systems language"},
            {"title":"Docs","url":"https://docs.rs","content":"API docs"},
            {"title":"No URL","content":"skip me"}
        ]}"#;
        let hits = parse_searxng(fixture, 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust");
        assert_eq!(hits[0].snippet, "Systems language");
        assert_eq!(hits[1].url, "https://docs.rs");
        let single = parse_searxng(fixture, 1).unwrap();
        assert_eq!(single.len(), 1);
        assert!(parse_searxng("not json", 3).is_err());
    }

    #[test]
    fn brave_request_sends_subscription_header_and_parser_maps_results() {
        let request = brave_request(BRAVE_ENDPOINT, "rust", 3, "brave-key").unwrap();
        assert_eq!(request.method, reqwest::Method::GET);
        assert!(request.url.starts_with(BRAVE_ENDPOINT));
        assert!(request.url.contains("q=rust"));
        assert!(request.url.contains("count=3"));
        assert_eq!(
            request.headers,
            vec![
                ("accept".to_owned(), "application/json".to_owned()),
                ("x-subscription-token".to_owned(), "brave-key".to_owned()),
            ]
        );
        let fixture = r#"{"web":{"results":[
            {"title":"Rust","url":"https://www.rust-lang.org","description":"Intro"},
            {"title":"Cargo","url":"https://doc.rust-lang.org/cargo","description":"Build tool"}
        ]}}"#;
        let hits = parse_brave(fixture, 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].title, "Cargo");
        assert_eq!(hits[1].snippet, "Build tool");
        assert!(parse_brave("{}", 5).unwrap().is_empty());
        assert!(parse_brave("not json", 5).is_err());
    }

    #[test]
    fn tavily_request_posts_json_with_api_key_and_parser_maps_results() {
        let request = tavily_request(TAVILY_ENDPOINT, "rust", 4, "tavily-key").unwrap();
        assert_eq!(request.method, reqwest::Method::POST);
        assert_eq!(request.url, TAVILY_ENDPOINT);
        let body: serde_json::Value =
            serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["query"], "rust");
        assert_eq!(body["max_results"], 4);
        assert_eq!(body["api_key"], "tavily-key");
        let fixture = r#"{"results":[
            {"title":"Rust","url":"https://www.rust-lang.org","content":"Intro"}
        ]}"#;
        let hits = parse_tavily(fixture, 3).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.rust-lang.org");
        assert_eq!(hits[0].snippet, "Intro");
        assert!(parse_tavily("{", 3).is_err());
    }

    #[test]
    fn exa_request_posts_json_with_api_key_header_and_parser_maps_results() {
        let request = exa_request(EXA_ENDPOINT, "rust", 2, "exa-key").unwrap();
        assert_eq!(request.method, reqwest::Method::POST);
        assert_eq!(request.url, EXA_ENDPOINT);
        assert!(
            request
                .headers
                .contains(&("x-api-key".to_owned(), "exa-key".to_owned()))
        );
        let body: serde_json::Value =
            serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["query"], "rust");
        assert_eq!(body["numResults"], 2);
        let fixture = r#"{"results":[
            {"title":"Rust","url":"https://www.rust-lang.org","text":"Language"}
        ]}"#;
        let hits = parse_exa(fixture, 3).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippet, "Language");
        assert!(parse_exa("null", 3).is_err());
    }

    #[test]
    fn bing_request_and_parser_decode_redirect_urls() {
        let request = bing_request(BING_ENDPOINT, "rust lang").unwrap();
        assert!(request.url.starts_with("https://www.bing.com/search?"));
        assert!(request.url.contains("q=rust+lang"));
        let html = concat!(
            r#"<ol id="b_results"><li class="b_algo"><h2><a href="https://www.bing.com/ck/a?!&amp;&amp;p=x&amp;u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3JnLw&amp;ntb=1">Rust <strong>Lang</strong></a></h2>"#,
            "<p class=\"b_lineclamp2\">Fast &amp; safe systems language</p></li>",
            r#"<li class="b_algo"><h2><a href="https://example.com/direct">Direct</a></h2><p>Snippet</p></li></ol>"#
        );
        let hits = parse_bing_html(html, 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://rust-lang.org/");
        assert_eq!(hits[0].title, "Rust Lang");
        assert_eq!(hits[0].snippet, "Fast & safe systems language");
        assert_eq!(hits[1].url, "https://example.com/direct");
    }

    #[tokio::test]
    async fn search_falls_back_to_bing_when_searxng_is_unavailable() {
        let html = r#"<li class="b_algo"><h2><a href="https://www.rust-lang.org/">Rust</a></h2><p>Fast language</p></li>"#;
        let (base, _server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let config = WebConfig {
            searxng_url: "http://127.0.0.1:1".into(),
            ..WebConfig::default()
        };
        let endpoints = WebEndpoints {
            bing: base,
            ..WebEndpoints::default()
        };
        let client = WebClient::with_endpoints(config, endpoints);
        let hits = client.search("rust", 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");
        assert_eq!(hits[0].title, "Rust");
    }

    #[test]
    fn cloud_providers_require_configured_api_key_env() {
        let mut config = WebConfig {
            search_provider: ConfiguredSearchProvider::Brave,
            ..WebConfig::default()
        };
        let error = read_api_key(&config).unwrap_err();
        assert!(error.to_string().contains("api_key_env"));

        config.api_key_env = Some("OCODE_TEST_MISSING_WEB_KEY_9F3A".into());
        let error = read_api_key(&config).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("OCODE_TEST_MISSING_WEB_KEY_9F3A")
        );
    }

    #[test]
    fn extractors_return_clean_markdown_without_scripts_or_styles() {
        let html = r#"<html><head><title>Test Page</title>
            <style>.hidden { color: red; }</style></head>
            <body><script>window.secret = "leak";</script>
            <article><h1>Heading</h1><p>The article body talks about Rust and web pages.</p>
            <p>Second paragraph with enough words to be readable content.</p></article>
            </body></html>"#;
        let cleaned = strip_script_and_style(html);
        assert!(!cleaned.contains("window.secret"));
        assert!(!cleaned.contains(".hidden"));
        assert!(cleaned.contains("Heading"));

        for extractor in [FetchExtractor::Legible, FetchExtractor::DomSmoothie] {
            let (_, markdown) =
                extract_markdown(&cleaned, "https://example.com/page", extractor).unwrap();
            assert!(
                markdown.contains("Heading"),
                "extractor {extractor:?} lost content"
            );
            assert!(!markdown.contains("window.secret"));
            assert!(!markdown.contains(".hidden"));
            assert!(!markdown.contains("<script"));
            assert!(!markdown.contains("<style"));
        }
        let leaked = "<p>Hello</p><script>bad()</script>";
        assert!(!sanitize_markdown(leaked).contains("bad()"));
    }

    #[tokio::test]
    async fn fetch_truncates_body_and_returns_final_url() {
        let html = concat!(
            "<html><head><title>Page</title></head><body>",
            "<article><p>Hello world</p></article></body></html>"
        );
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let mut config = local_config(&base);
        config.web.fetch_max_bytes = 64;
        let client = WebClient::new(config.web.clone());
        let page = client.fetch(&format!("{base}/page"), None).await.unwrap();
        assert!(page.truncated);
        assert_eq!(page.url, format!("{base}/page"));
        assert!(server.await.unwrap() == 1);

        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let mut config = local_config(&base);
        config.web.fetch_max_bytes = 4096;
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/page"), Some(4096))
            .await
            .unwrap();
        assert!(!page.truncated);
        assert!(page.markdown.contains("Hello world"));
        assert_eq!(page.title.as_deref(), Some("Page"));
        assert!(server.await.unwrap() == 1);
    }

    #[tokio::test]
    async fn fetch_rejects_private_target_before_any_request() {
        let config = WebConfig {
            block_private_ips: true,
            ..WebConfig::default()
        };
        let client = WebClient::new(config);
        let error = client.fetch("http://127.0.0.1:9/", None).await.unwrap_err();
        assert!(error.to_string().contains("blocked"));
    }

    #[tokio::test]
    async fn web_fetch_tool_wraps_untrusted_data() {
        let html = concat!(
            "<html><head><title>Page</title></head><body>",
            "<article><h1>Title</h1><p>Body text</p></article></body></html>"
        );
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), local_config(&base), approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let result = registry
            .execute(
                &call("web_fetch", json!({"url": format!("{base}/doc")})),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.starts_with(UNTRUSTED_START));
        assert!(result.content.ends_with(UNTRUSTED_END));
        assert!(result.content.contains("Body text"));
        assert!(!result.content.contains("<script"));
        assert!(approval.requests().is_empty());
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn web_tools_error_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = local_config("http://127.0.0.1:1");
        config.web.enabled = false;
        let ctx = context(
            dir.path(),
            config,
            Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        );
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        for (name, input) in [
            ("web_search", json!({"query": "rust"})),
            ("web_fetch", json!({"url": "https://example.com"})),
        ] {
            let result = registry.execute(&call(name, input), &ctx).await.unwrap();
            assert!(result.is_error);
            assert!(result.content.contains("disabled"));
        }
    }

    #[tokio::test]
    async fn web_fetch_asks_for_approval_on_unlisted_domain_and_honors_denial() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = local_config("http://127.0.0.1:1");
        config.web.allow_domains = Vec::new();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
        let ctx = context(dir.path(), config, approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let result = registry
            .execute(
                &call("web_fetch", json!({"url": "http://127.0.0.1:9/page"})),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(result.content.contains("approval denied"));
        let requests = approval.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].category, ApprovalCategory::WebAccess);
    }

    #[tokio::test]
    async fn web_search_uses_searxng_server_and_returns_json_hits() {
        let fixture = r#"{"results":[
            {"title":"Rust","url":"https://www.rust-lang.org","content":"Language"}
        ]}"#;
        let (base, server) =
            spawn_http_server(vec![(200, "application/json".into(), fixture.into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), local_config(&base), approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let result = registry
            .execute(
                &call("web_search", json!({"query": "rust", "max_results": 1})),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.is_error, "{}", result.content);
        let hits: Vec<SearchHit> = serde_json::from_str(&result.content).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.rust-lang.org");
        assert!(approval.requests().is_empty());
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn web_search_cloud_provider_checks_policy_before_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = local_config("http://127.0.0.1:1");
        config.web.search_provider = ConfiguredSearchProvider::Brave;
        config.web.allow_domains = Vec::new();
        config.web.api_key_env = Some("OCODE_TEST_MISSING_WEB_KEY_4C1B".into());
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), config, approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let result = registry
            .execute(&call("web_search", json!({"query": "rust"})), &ctx)
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(result.content.contains("OCODE_TEST_MISSING_WEB_KEY_4C1B"));
        let requests = approval.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].category, ApprovalCategory::WebAccess);
        assert!(requests[0].description.contains("api.search.brave.com"));
    }

    #[tokio::test]
    async fn web_fetch_uses_a_saved_allow_rule_without_asking() {
        let html = "<html><head><title>Weather</title></head><body><article><p>Sunny 20C</p></article></body></html>";
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
        std::fs::write(
            dir.path().join(".ocode/permissions"),
            "allow web_fetch: 127.0.0.1\n",
        )
        .unwrap();
        let mut config = local_config(&base);
        config.web.allow_domains = Vec::new();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
        let ctx = context(dir.path(), config, approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let result = registry
            .execute(
                &call("web_fetch", json!({"url": format!("{base}/page")})),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.is_error, "{}", result.content);
        assert!(approval.requests().is_empty());
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn web_fetch_approve_always_saves_the_domain_rule_once() {
        let html = "<html><head><title>Weather</title></head><body><article><p>Sunny 20C</p></article></body></html>";
        let (base, server) = spawn_http_server(vec![
            (200, "text/html".into(), html.into()),
            (200, "text/html".into(), html.into()),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut config = local_config(&base);
        config.web.allow_domains = Vec::new();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::ApproveAlways));
        let ctx = context(dir.path(), config, approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        for path in ["page", "other"] {
            let result = registry
                .execute(
                    &call("web_fetch", json!({"url": format!("{base}/{path}")})),
                    &ctx,
                )
                .await
                .unwrap();
            assert!(!result.is_error, "{}", result.content);
        }
        assert_eq!(approval.requests().len(), 1);
        assert_eq!(server.await.unwrap(), 2);
        let saved = std::fs::read_to_string(dir.path().join(".ocode/permissions")).unwrap();
        assert_eq!(saved.trim(), "allow web_fetch: 127.0.0.1");
    }

    #[test]
    fn sanitize_markdown_strips_ansi_escape_sequences() {
        assert_eq!(
            sanitize_markdown("\u{1b}[1;32mSunny\u{1b}[0m 20C"),
            "Sunny 20C"
        );
    }

    #[tokio::test]
    async fn fetch_decodes_gzip_responses() {
        let gzip_body: [u8; 101] = [
            31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 61, 141, 209, 9, 192, 32, 12, 68, 87, 113, 131, 44,
            16, 242, 219, 174, 97, 53, 160, 16, 73, 208, 64, 105, 167, 175, 173, 208, 207, 187,
            123, 143, 195, 226, 77, 8, 11, 199, 76, 232, 213, 133, 105, 187, 171, 25, 103, 132, 21,
            17, 214, 120, 104, 190, 8, 99, 247, 154, 222, 214, 104, 103, 17, 13, 73, 155, 117, 30,
            131, 115, 56, 181, 203, 212, 108, 42, 63, 6, 75, 131, 239, 230, 1, 63, 182, 222, 230,
            109, 0, 0, 0,
        ];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 8192];
            let _ = stream.read(&mut buffer).await;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                gzip_body.len()
            );
            let _ = stream.write_all(headers.as_bytes()).await;
            let _ = stream.write_all(&gzip_body).await;
            let _ = stream.shutdown().await;
        });
        let base = format!("http://127.0.0.1:{}", address.port());
        let client = WebClient::new(local_config(&base).web);
        let page = client.fetch(&format!("{base}/page"), None).await.unwrap();
        assert!(page.title.as_deref() == Some("Gzipped"), "{:?}", page.title);
        assert!(
            page.markdown.contains("Hello compressed world"),
            "{}",
            page.markdown
        );
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_returns_plain_text_and_json_without_html_processing() {
        let (base, server) = spawn_http_server(vec![
            (
                200,
                "text/plain; charset=utf-8".into(),
                "Chernivtsi: +3C, light rain".into(),
            ),
            (200, "application/json".into(), "{\"temp\":3}".into()),
        ])
        .await;
        let client = WebClient::new(local_config(&base).web);
        let text = client.fetch(&format!("{base}/text"), None).await.unwrap();
        assert_eq!(text.markdown, "Chernivtsi: +3C, light rain");
        assert!(text.title.is_none());
        let json = client.fetch(&format!("{base}/json"), None).await.unwrap();
        assert_eq!(json.markdown, "{\"temp\":3}");
        assert_eq!(server.await.unwrap(), 2);
    }

    #[tokio::test]
    async fn fetch_rejects_binary_content_types_with_a_clear_error() {
        let (base, server) =
            spawn_http_server(vec![(200, "image/png".into(), "not an image".into())]).await;
        let client = WebClient::new(local_config(&base).web);
        let error = client
            .fetch(&format!("{base}/pic.png"), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("image/png"), "{error}");
        assert_eq!(server.await.unwrap(), 1);
    }

    fn fake_renderer(dir: &Path, name: &str, body: &str) -> String {
        let script = dir.join(name);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ni=0\nwhile [ $i -lt 12 ]; do printf '%s' '{body}'; i=$((i+1)); done\n"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        script.display().to_string()
    }

    #[tokio::test]
    async fn auto_reads_through_curl_impersonation_when_http_is_blocked() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("fake-curl");
        let body = "Storm warning for the mountains with heavy snow overnight. ".repeat(40);
        std::fs::write(
            &curl,
            format!(
                "#!/bin/sh\ncat <<'EOF'\n<html><head><title>Forecast</title></head><body><article><p>{body}</p></article></body></html>\nEOF\n"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.curl_bin = curl.display().to_string();
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("Storm warning for the mountains"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn fetch_renders_with_moli_when_http_is_blocked() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let moli_bin = fake_renderer(
            dir.path(),
            "fake-moli",
            "# Rendered. Forecast: light rain tomorrow with winds picking up before evening. ",
        );
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.moli_bin = moli_bin;
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("Forecast: light rain tomorrow"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn auto_render_falls_back_to_http_when_moli_is_missing() {
        let html =
            "<html><head><title>App</title></head><body><div id=\"root\"></div></body></html>";
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.moli_bin = "/nonexistent/moli-binary".into();
        let client = WebClient::new(config.web.clone());
        let page = client.fetch(&format!("{base}/app"), None).await.unwrap();
        assert!(page.html);
        assert!(page.markdown.contains("title: App"), "{}", page.markdown);
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn moli_renderer_can_be_forced_without_http() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-moli");
        std::fs::write(&script, "#!/bin/sh\nprintf 'rendered text only'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = local_config("http://127.0.0.1:1");
        config.web.renderer = WebRenderer::Moli;
        config.web.moli_bin = script.display().to_string();
        let client = WebClient::new(config.web.clone());
        let page = client.fetch("https://example.com", None).await.unwrap();
        assert_eq!(page.markdown, "rendered text only");
    }
    #[tokio::test]
    async fn repeated_fetch_of_the_same_url_uses_the_cache_without_asking_again() {
        let html = "<html><head><title>Weather</title></head><body><article><p>Sunny 20C with a light breeze all afternoon and a clear evening</p></article></body></html>";
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let mut config = local_config(&base);
        config.web.allow_domains = Vec::new();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), config, approval.clone());
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let input = call("web_fetch", json!({"url": format!("{base}/page")}));
        let first = registry.execute(&input, &ctx).await.unwrap();
        assert!(!first.is_error, "{}", first.content);
        let second = registry.execute(&input, &ctx).await.unwrap();
        assert!(!second.is_error, "{}", second.content);
        assert_eq!(first.content, second.content);
        assert_eq!(approval.requests().len(), 1);
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn output_limit_truncates_markdown_not_the_html_input() {
        let html = format!(
            "<html><head><title>Weather</title><style>body {{{} }}</style></head><body><article><p>Sunny 20C with a light breeze all afternoon</p></article></body></html>",
            " margin: 0; padding: 0; background: #000;".repeat(40)
        );
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html)]).await;
        let client = WebClient::new(local_config(&base).web);
        let page = client
            .fetch(&format!("{base}/page"), Some(120))
            .await
            .unwrap();
        assert!(page.markdown.contains("Sunny 20C"), "{}", page.markdown);
        assert!(!page.markdown.contains("background"), "{}", page.markdown);
        assert!(page.markdown.len() <= 120, "{}", page.markdown.len());
        assert_eq!(server.await.unwrap(), 1);
    }
    #[tokio::test]
    async fn a_cached_page_is_capped_per_request_not_at_storage() {
        let html = "<html><head><title>Long</title></head><body><article><p>First sentence here. Second sentence with more words. Third sentence finishes the paragraph.</p></article></body></html>";
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html.into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(
            dir.path(),
            local_config(&base),
            Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        );
        let mut registry = ToolRegistry::new();
        register_web_tools(&mut registry);
        let small = registry
            .execute(
                &call(
                    "web_fetch",
                    json!({"url": format!("{base}/page"), "max_bytes": 40}),
                ),
                &ctx,
            )
            .await
            .unwrap();
        assert!(small.content.contains("truncated at"), "{}", small.content);
        let full = registry
            .execute(
                &call("web_fetch", json!({"url": format!("{base}/page")})),
                &ctx,
            )
            .await
            .unwrap();
        assert!(full.content.contains("Third sentence"), "{}", full.content);
        assert_eq!(server.await.unwrap(), 1);
    }
    #[tokio::test]
    async fn fetch_renders_with_blood_when_moli_is_missing() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let blood_bin = fake_renderer(
            dir.path(),
            "fake-blood",
            "# Blood page. Forecast: drizzle tomorrow with low cloud over the hills until midnight. ",
        );
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.blood_bin = blood_bin;
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("Forecast: drizzle tomorrow"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn auto_skips_a_renderer_that_outputs_nothing() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let blood = dir.path().join("fake-blood");
        std::fs::write(&blood, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&blood, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let moli_bin = fake_renderer(
            dir.path(),
            "fake-moli",
            "Moli page body with the full forecast for the week ahead. ",
        );
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.blood_bin = blood.display().to_string();
        config.web.moli_bin = moli_bin;
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("Moli page body"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn blood_renderer_can_be_forced_without_http() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-blood");
        std::fs::write(&script, "#!/bin/sh\nprintf 'blood markdown only'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = local_config("http://127.0.0.1:1");
        config.web.renderer = WebRenderer::Blood;
        config.web.blood_bin = script.display().to_string();
        let client = WebClient::new(config.web.clone());
        let page = client.fetch("https://example.com", None).await.unwrap();
        assert_eq!(page.markdown, "blood markdown only");
    }

    #[tokio::test]
    async fn auto_render_renders_a_short_extraction_instead_of_trusting_it() {
        let filler = "Weather in Chernivtsi stays cold and damp through the whole week. ".repeat(8);
        let html = format!(
            "<html><head><title>Forecast</title></head><body><main><p>{filler}</p></main></body></html>"
        );
        let (base, server) = spawn_http_server(vec![(200, "text/html".into(), html)]).await;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-blood");
        let body = "Rendered outlook: snow on Friday morning with strong wind. ".repeat(20);
        std::fs::write(
            &script,
            format!("#!/bin/sh\ncat <<'EOF'\n# Forecast\n\n{body}\nEOF\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.blood_bin = script.display().to_string();
        let client = WebClient::new(config.web.clone());
        let page = client.fetch(&format!("{base}/thin"), None).await.unwrap();
        assert!(
            page.markdown
                .contains("Rendered outlook: snow on Friday morning"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn auto_picks_the_longest_readable_renderer() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("moli-ran");
        let blood_bin = fake_renderer(
            dir.path(),
            "fake-blood",
            "Blood page forecast: drizzle tomorrow with a biting wind. ",
        );
        let moli = dir.path().join("fake-moli");
        std::fs::write(
            &moli,
            format!(
                "#!/bin/sh\ntouch {}\ni=0\nwhile [ $i -lt 12 ]; do printf '%s' 'Moli page forecast: heavy snow on Friday morning with a strong wind. '; i=$((i+1)); done\n",
                marker.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&moli, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.blood_bin = blood_bin;
        config.web.moli_bin = moli.display().to_string();
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("heavy snow on Friday morning"),
            "{}",
            page.markdown
        );
        assert!(marker.exists(), "auto never ran moli");
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn auto_ignores_a_short_block_page_from_a_renderer() {
        let (base, server) =
            spawn_http_server(vec![(403, "text/html".into(), "Forbidden".into())]).await;
        let dir = tempfile::tempdir().unwrap();
        let blood = dir.path().join("fake-blood");
        std::fs::write(
            &blood,
            "#!/bin/sh\nprintf 'SORRY Something went wrong on our end'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&blood, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let moli_bin = fake_renderer(
            dir.path(),
            "fake-moli",
            "Moli page forecast: clear skies and light wind through the afternoon. ",
        );
        let mut config = local_config(&base);
        config.web.renderer = WebRenderer::Auto;
        config.web.blood_bin = blood.display().to_string();
        config.web.moli_bin = moli_bin;
        let client = WebClient::new(config.web.clone());
        let page = client
            .fetch(&format!("{base}/blocked"), None)
            .await
            .unwrap();
        assert!(
            page.markdown.contains("clear skies and light wind"),
            "{}",
            page.markdown
        );
        assert_eq!(server.await.unwrap(), 1);
    }
}
