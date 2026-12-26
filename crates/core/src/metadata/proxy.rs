//! Network proxy resolution and `ureq` TLS/Agent builder (System / Direct / Custom).

use crate::error::MetadataError;
use crate::model::ProxyMode;
use std::time::Duration;

const USER_AGENT: &str = "DoujinVault/0.2 (Windows; Native Rust)";

const PROXY_ENV_KEYS: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// Mask any `userinfo@` credentials inside a proxy URI before displaying or logging.
pub fn redact_proxy_url(url: &str) -> String {
    let trimmed = url.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return match trimmed.find('@') {
            Some(at) => format!("***@{}", &trimmed[at + 1..]),
            None => trimmed.to_string(),
        };
    };
    let rest = &trimmed[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return trimmed.to_string();
    };
    format!("{}***@{}", &trimmed[..scheme_end + 3], &rest[at + 1..])
}

/// Validate user-entered proxy settings before persisting or connecting.
pub fn validate_proxy_settings(mode: ProxyMode, custom_url: &str) -> Result<(), MetadataError> {
    if mode != ProxyMode::Custom {
        return Ok(());
    }
    let trimmed = custom_url.trim();
    if trimmed.is_empty() {
        return Err(MetadataError::Http(
            "已選擇「自訂代理」，請填寫代理網址（例如 http://127.0.0.1:7897 或 socks5://127.0.0.1:7897）"
                .to_string(),
        ));
    }
    let safe_url = redact_proxy_url(trimmed);
    ureq::Proxy::new(trimmed)
        .map(|_| ())
        .map_err(|e| MetadataError::Http(format!("自訂代理網址格式錯誤 ({safe_url}): {e}")))
}

/// Return a human-readable summary of the currently active OS/environment proxy, if any.
pub fn describe_system_proxy() -> Option<String> {
    for key in PROXY_ENV_KEYS {
        let Ok(val) = std::env::var(key) else {
            continue;
        };
        let trimmed = val.trim();
        if !trimmed.is_empty() && ureq::Proxy::new(trimmed).is_ok() {
            return Some(redact_proxy_url(trimmed));
        }
    }
    read_windows_system_proxy().map(|u| redact_proxy_url(&u))
}

/// Parse Windows `Internet Settings\ProxyServer` registry value into a normalized proxy URI.
///
/// Supports both single-endpoint strings (`127.0.0.1:7897`, `http://127.0.0.1:7897`,
/// `socks5://127.0.0.1:1080`) and per-protocol semicolon lists
/// (`http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892`).
pub fn parse_windows_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('=') {
        let mut https_val: Option<&str> = None;
        let mut http_val: Option<&str> = None;
        let mut socks5_val: Option<&str> = None;
        let mut socks4_val: Option<&str> = None;

        for entry in trimmed.split(';') {
            let Some((k, v)) = entry.split_once('=') else {
                continue;
            };
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match k.trim().to_ascii_lowercase().as_str() {
                "https" => https_val = Some(val),
                "http" => http_val = Some(val),
                "socks" | "socks5" | "socks5h" => socks5_val = Some(val),
                "socks4" | "socks4a" => socks4_val = Some(val),
                _ => {}
            }
        }

        if let Some(v) = https_val.or(http_val) {
            return Some(ensure_scheme(v, "http"));
        }
        if let Some(v) = socks5_val {
            return Some(ensure_scheme(v, "socks5"));
        }
        if let Some(v) = socks4_val {
            return Some(ensure_scheme(v, "socks4"));
        }
        return None;
    }

    Some(ensure_scheme(trimmed, "http"))
}

fn ensure_scheme(endpoint: &str, default_scheme: &str) -> String {
    if endpoint.contains("://") {
        endpoint.to_string()
    } else {
        format!("{default_scheme}://{endpoint}")
    }
}

/// Resolve the `ureq::Proxy` and human-readable route label for a given mode & custom URL.
pub(crate) fn resolve_proxy(
    mode: ProxyMode,
    custom_url: Option<&str>,
) -> Result<(Option<ureq::Proxy>, String), MetadataError> {
    match mode {
        ProxyMode::Direct => Ok((None, "直接連線".to_string())),
        ProxyMode::System => {
            if let Some(env_proxy) = ureq::Proxy::try_from_env() {
                let desc = redact_proxy_url(&env_proxy.uri().to_string());
                return Ok((Some(env_proxy), format!("系統代理 ({desc})")));
            }
            if let Some(win_url) = read_windows_system_proxy()
                && let Ok(win_proxy) = ureq::Proxy::new(&win_url)
            {
                let safe_url = redact_proxy_url(&win_url);
                return Ok((Some(win_proxy), format!("系統代理 ({safe_url})")));
            }
            Ok((None, "系統代理（未偵測到代理，將直連）".to_string()))
        }
        ProxyMode::Custom => {
            let trimmed = custom_url.map(str::trim).unwrap_or("");
            validate_proxy_settings(ProxyMode::Custom, trimmed)?;
            let safe_url = redact_proxy_url(trimmed);
            let proxy = ureq::Proxy::new(trimmed).map_err(|e| {
                MetadataError::Http(format!("自訂代理網址格式錯誤 ({safe_url}): {e}"))
            })?;
            Ok((Some(proxy), format!("自訂代理 ({safe_url})")))
        }
    }
}

/// Build a `ureq` `Config` explicitly pinned to `TlsProvider::NativeTls` and the selected proxy mode.
pub(crate) fn build_agent_config(
    mode: ProxyMode,
    custom_url: Option<&str>,
    timeout: Duration,
) -> Result<(ureq::config::Config, String), MetadataError> {
    let (proxy, route_desc) = resolve_proxy(mode, custom_url)?;

    let tls_config = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();

    let cfg = ureq::Agent::config_builder()
        .tls_config(tls_config)
        .proxy(proxy)
        .timeout_global(Some(timeout))
        .user_agent(USER_AGENT)
        .build();

    Ok((cfg, route_desc))
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn query_reg_dword(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{REG_DWORD, RegQueryValueExW};
    let wide = to_wide_null(name);
    let mut value_type: u32 = 0;
    let mut val: u32 = 0;
    let mut data_len: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: Reading a 4-byte REG_DWORD from an open registry key into `val`.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            (&mut val as *mut u32).cast::<u8>(),
            &mut data_len,
        )
    };
    (status == 0 && value_type == REG_DWORD).then_some(val)
}

#[cfg(windows)]
fn query_reg_string(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ, RegQueryValueExW};
    let wide = to_wide_null(name);
    let mut server_type: u32 = 0;
    let mut byte_len: u32 = 0;
    // SAFETY: Querying required buffer size for REG_SZ value.
    let size_status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            std::ptr::null(),
            &mut server_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if size_status != 0
        || (server_type != REG_SZ && server_type != REG_EXPAND_SZ)
        || !(2..=8192).contains(&byte_len)
    {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual_bytes = (buf.len() * 2) as u32;
    // SAFETY: Reading UTF-16 string into sufficiently sized `buf`.
    let read_status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            std::ptr::null(),
            &mut server_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut actual_bytes,
        )
    };
    if read_status != 0 {
        return None;
    }
    let valid_words = (actual_bytes as usize / 2).min(buf.len());
    let slice = &buf[..valid_words];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

#[cfg(windows)]
fn read_windows_system_proxy() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            // SAFETY: Handle was opened successfully by `RegOpenKeyExW`.
            unsafe { RegCloseKey(self.0) };
        }
    }

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey: HKEY = std::ptr::null_mut();
    // SAFETY: Standard read-only Win32 registry query on HKCU Internet Settings.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != 0 || hkey.is_null() {
        return None;
    }
    let _guard = RegKeyGuard(hkey);

    if query_reg_dword(hkey, "ProxyEnable") != Some(1) {
        return None;
    }
    let raw = query_reg_string(hkey, "ProxyServer")?;
    parse_windows_proxy_server(&raw)
}

#[cfg(not(windows))]
fn read_windows_system_proxy() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_windows_proxy_server("http://127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy_server("socks5://127.0.0.1:1080").as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            parse_windows_proxy_server(
                "http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892"
            )
            .as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080").as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(parse_windows_proxy_server("   "), None);
    }

    #[test]
    fn direct_mode_always_disables_proxy_and_custom_mode_validates_url() {
        let (direct_cfg, desc) = build_agent_config(
            ProxyMode::Direct,
            Some("http://127.0.0.1:7890"),
            Duration::from_secs(5),
        )
        .expect("direct config must succeed");
        assert!(
            direct_cfg.proxy().is_none(),
            "Direct mode must ignore any proxy"
        );
        assert_eq!(desc, "直接連線");
        assert_eq!(
            direct_cfg.tls_config().provider(),
            ureq::tls::TlsProvider::NativeTls
        );

        // Custom mode rejects empty and malformed URLs cleanly
        assert!(build_agent_config(ProxyMode::Custom, None, Duration::from_secs(5)).is_err());
        assert!(
            build_agent_config(ProxyMode::Custom, Some("   "), Duration::from_secs(5)).is_err()
        );
        assert!(
            build_agent_config(
                ProxyMode::Custom,
                Some("://not-valid"),
                Duration::from_secs(5)
            )
            .is_err()
        );

        // Custom mode accepts HTTP, SOCKS5, SOCKS5h, and bare host:port
        let (custom_http, _) = build_agent_config(
            ProxyMode::Custom,
            Some("http://127.0.0.1:7897"),
            Duration::from_secs(5),
        )
        .expect("custom http proxy must build");
        assert!(custom_http.proxy().is_some());

        let (custom_socks, _) = build_agent_config(
            ProxyMode::Custom,
            Some("socks5h://127.0.0.1:7897"),
            Duration::from_secs(5),
        )
        .expect("custom socks5h proxy must build");
        assert!(custom_socks.proxy().is_some());
    }
}
