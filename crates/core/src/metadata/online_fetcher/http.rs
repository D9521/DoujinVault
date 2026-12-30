//! HTTP client, rate-limiting, cancelable backoff, and bounded body readers.

use super::OnlineFetchConfig;
use super::query::format_auth_header;
use crate::error::MetadataError;
use crate::metadata::proxy::build_agent_config;
use crate::model::BatchIntervalPreset;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const NHENTAI_MIN_INTERVAL: Duration = Duration::from_millis(1500);
const EH_WEB_MIN_INTERVAL: Duration = Duration::from_millis(1200);
const EH_API_MIN_INTERVAL: Duration = Duration::from_millis(900);
const CUSTOM_MIN_INTERVAL: Duration = Duration::from_millis(900);
const SAUCENAO_MIN_INTERVAL: Duration = Duration::from_millis(6000);

pub(super) const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const BACKOFF_SCHEDULE_SECS: [u64; 2] = [10, 25];
pub(super) const MAX_JSON_BODY_BYTES: u64 = 2 * 1024 * 1024;
const MAX_HTML_BODY_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum RateHost {
    Nhentai,
    EHentaiWeb,
    EHentaiApi,
    Custom,
    SauceNao,
}

impl RateHost {
    fn min_interval(self, preset: BatchIntervalPreset) -> Duration {
        let base_ms = match self {
            Self::Nhentai => NHENTAI_MIN_INTERVAL.as_millis() as u64,
            Self::EHentaiWeb => EH_WEB_MIN_INTERVAL.as_millis() as u64,
            Self::EHentaiApi => EH_API_MIN_INTERVAL.as_millis() as u64,
            Self::Custom => CUSTOM_MIN_INTERVAL.as_millis() as u64,
            Self::SauceNao => SAUCENAO_MIN_INTERVAL.as_millis() as u64,
        };
        Duration::from_millis(preset.scale_millis(base_ms))
    }
}

/// Stores the next allowed request timestamp (`next_allowed`) per host so concurrent callers
/// serialize cleanly by `min_interval` rather than firing simultaneously.
static NEXT_HOST_SLOT_AT: Mutex<Option<HashMap<RateHost, Instant>>> = Mutex::new(None);

pub(crate) fn build_agent(cfg: &OnlineFetchConfig) -> Result<ureq::Agent, MetadataError> {
    let (agent_cfg, _route) =
        build_agent_config(cfg.proxy_mode, cfg.proxy_url.as_deref(), HTTP_TIMEOUT)?;
    Ok(agent_cfg.into())
}

/// Probe HTTPS connectivity through the configured network mode (System / Direct / Custom)
/// and return a concise status message with round-trip latency.
pub fn test_network_connectivity(cfg: &OnlineFetchConfig) -> Result<String, MetadataError> {
    let (agent_cfg, route_desc) =
        build_agent_config(cfg.proxy_mode, cfg.proxy_url.as_deref(), PROBE_TIMEOUT)?;
    let agent: ureq::Agent = agent_cfg.into();

    let started = Instant::now();
    let res = agent
        .get("https://api.e-hentai.org/api.php")
        .header("Accept", "application/json")
        .call();
    let elapsed_ms = started.elapsed().as_millis();

    match res {
        Ok(_) => Ok(format!("連線成功（{elapsed_ms} ms ｜ {route_desc}）")),
        Err(ureq::Error::StatusCode(code)) if (200..500).contains(&code) => Ok(format!(
            "連線成功（HTTP {code}，{elapsed_ms} ms ｜ {route_desc}）"
        )),
        Err(e) => Err(MetadataError::Http(format!(
            "連線失敗（{route_desc}）：{e}"
        ))),
    }
}

pub(super) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

/// Sleep for `duration` while waking every 100ms to check the cancellation flag.
/// Returns `false` if cancelled before completion.
pub fn sleep_cancelable(duration: Duration, cancel: Option<&AtomicBool>) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if is_cancelled(cancel) {
            return false;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(rem.min(Duration::from_millis(100)));
    }
    !is_cancelled(cancel)
}

pub(super) fn enforce_host_rate_limit(
    host: RateHost,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<(), MetadataError> {
    if is_cancelled(cancel) {
        return Err(MetadataError::Cancelled);
    }
    let min_interval = host.min_interval(preset);
    let wait_for = {
        let mut guard = NEXT_HOST_SLOT_AT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        let now = Instant::now();
        let next_allowed = map.get(&host).copied().unwrap_or(now);
        let slot = next_allowed.max(now);
        let wait = slot.saturating_duration_since(now);
        map.insert(host, slot + min_interval);
        wait
    };
    if !wait_for.is_zero() && !sleep_cancelable(wait_for, cancel) {
        return Err(MetadataError::Cancelled);
    }
    Ok(())
}

fn backoff_or_err(
    attempt: usize,
    cancel: Option<&AtomicBool>,
    final_err: MetadataError,
) -> Result<(), MetadataError> {
    let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) else {
        return Err(final_err);
    };
    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
        return Err(MetadataError::Cancelled);
    }
    Ok(())
}

pub(super) fn read_bounded_body(
    resp: &mut ureq::http::Response<ureq::Body>,
    limit: u64,
    err_prefix: &str,
) -> Result<String, MetadataError> {
    resp.body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|e| MetadataError::Http(format!("{err_prefix}：{e}")))
}

pub(super) fn get_nhentai_v2_json(
    agent: &ureq::Agent,
    url: &str,
    api_key: Option<&str>,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<String, MetadataError> {
    for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
        enforce_host_rate_limit(RateHost::Nhentai, preset, cancel)?;
        let mut req = agent.get(url).header("Accept", "application/json");
        if let Some(key) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Authorization", &format_auth_header(key));
        }

        match req.call() {
            Ok(mut resp) => {
                return read_bounded_body(&mut resp, MAX_JSON_BODY_BYTES, "讀取 nhentai 回應失敗");
            }
            Err(ureq::Error::StatusCode(401)) => {
                return Err(MetadataError::AuthRejected(
                    "nhentai API Key 無效或已過期（HTTP 401），請於設定重新核對 API Key".into(),
                ));
            }
            Err(ureq::Error::StatusCode(403)) => {
                return Err(MetadataError::AuthRejected(
                    "nhentai 拒絕連線（HTTP 403 / Cloudflare 或 API 權限不足），請核對 API Key 與代理設定"
                        .into(),
                ));
            }
            Err(ureq::Error::StatusCode(404)) => {
                return Err(MetadataError::Http(format!(
                    "nhentai 查無目標端點或畫廊（HTTP 404）：{url}"
                )));
            }
            Err(ureq::Error::StatusCode(429)) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::RateLimited(
                    "nhentai 請求頻率受限（HTTP 429，退避重試後仍受限）".into(),
                ),
            )?,
            Err(ureq::Error::StatusCode(code)) if (500..=599).contains(&code) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::Http(format!("nhentai 伺服器暫時異常（HTTP {code}）")),
            )?,
            Err(e) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::Http(format!("請求 nhentai 失敗：{e}")),
            )?,
        }
    }
    Err(MetadataError::Http("請求 nhentai 失敗".to_string()))
}

pub(super) fn get_ehentai_html(
    agent: &ureq::Agent,
    url: &str,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<String, MetadataError> {
    for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
        enforce_host_rate_limit(RateHost::EHentaiWeb, preset, cancel)?;
        match agent.get(url).call() {
            Ok(mut resp) => {
                let html =
                    read_bounded_body(&mut resp, MAX_HTML_BODY_BYTES, "讀取 E-Hentai 回應失敗")?;
                if html.contains("Your IP address has been temporarily banned") {
                    return Err(MetadataError::RateLimited(
                        "E-Hentai 暫時限制目前 IP 存取（請稍候或切換代理節點）".into(),
                    ));
                }
                return Ok(html);
            }
            Err(ureq::Error::StatusCode(429)) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::RateLimited("E-Hentai 請求過於頻繁（HTTP 429）".into()),
            )?,
            Err(e) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::Http(format!("請求 E-Hentai 失敗：{e}")),
            )?,
        }
    }
    Err(MetadataError::Http("請求 E-Hentai 失敗".to_string()))
}

pub(super) fn post_ehentai_gdata_body(
    agent: &ureq::Agent,
    req_body: &str,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<String, MetadataError> {
    for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
        enforce_host_rate_limit(RateHost::EHentaiApi, preset, cancel)?;
        match agent
            .post("https://api.e-hentai.org/api.php")
            .header("Content-Type", "application/json")
            .send(req_body.as_bytes())
        {
            Ok(mut resp) => {
                let text = read_bounded_body(
                    &mut resp,
                    MAX_JSON_BODY_BYTES,
                    "讀取 E-Hentai API 回應失敗",
                )?;
                if text.contains("Your IP address has been temporarily banned") {
                    return Err(MetadataError::RateLimited(
                        "E-Hentai API 暫時限制目前 IP 存取".into(),
                    ));
                }
                return Ok(text);
            }
            Err(ureq::Error::StatusCode(429)) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::RateLimited("E-Hentai API 請求過於頻繁（HTTP 429）".into()),
            )?,
            Err(e) => backoff_or_err(
                attempt,
                cancel,
                MetadataError::Http(format!("請求 E-Hentai API 失敗: {e}")),
            )?,
        }
    }
    Err(MetadataError::Http("請求 E-Hentai API 失敗".to_string()))
}
