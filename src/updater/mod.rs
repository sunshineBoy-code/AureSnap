//! Native Windows self-updater built directly on WinHTTP (`winhttp.dll`),
//! FIPS 180-4 SHA-256 verification, and atomic NTFS binary swap with rollback.
//!
//! Zero external crates beyond the workspace's existing `windows` and `serde_json`.

use std::cmp::Ordering;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

use crate::config::AppConfig;

/// Current compiled package version from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Maximum response size for JSON metadata and `.sha256` text payloads (2 MiB).
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
/// Maximum response size for binary executable downloads (64 MiB).
const MAX_BINARY_BYTES: usize = 64 * 1024 * 1024;
/// Minimum valid Windows PE executable size (64 KiB).
const MIN_PE_BYTES: usize = 65_536;
/// Network timeout for DNS resolve, TCP connect, send, and receive (15 seconds).
const HTTP_TIMEOUT_MS: i32 = 15_000;
/// Maximum number of HTTPS redirects followed per HTTP request.
const MAX_REDIRECTS: usize = 5;
/// Maximum time to wait for the previous process PID to exit on restart (5 seconds).
const WAIT_OLD_PID_TIMEOUT_MS: u32 = 5_000;

/// Metadata describing an available software update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub download_url: String,
    pub sha256_url: Option<String>,
    pub sha256_hex: Option<String>,
    pub html_url: String,
}

/// Outcome returned by [`check_for_updates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String },
    Available(UpdateInfo),
    NotConfigured,
}

/// RAII wrapper for WinHTTP `HINTERNET` handles.
struct HInternetGuard(*mut c_void);

impl HInternetGuard {
    fn new(handle: *mut c_void) -> Option<Self> {
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for HInternetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// RAII wrapper for a Win32 process `HANDLE`.
struct ProcessHandleGuard(HANDLE);

impl Drop for ProcessHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Parses a semantic version string (`major.minor.patch[-prerelease][+build]`),
/// optionally prefixed with a single `v` or `V`.
pub fn parse_semver(s: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    let rest = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);

    let without_build = if let Some((before, build)) = rest.split_once('+') {
        if build.is_empty()
            || build.split('.').any(|seg| {
                seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
        before
    } else {
        rest
    };

    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) => {
            if pre.is_empty()
                || pre.split('.').any(|seg| {
                    seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return None;
            }
            (c, Some(pre.to_string()))
        }
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major_str = parts.next()?;
    let minor_str = parts.next()?;
    let patch_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let parse_num = |part: &str| -> Option<u64> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<u64>().ok()
    };

    Some((
        parse_num(major_str)?,
        parse_num(minor_str)?,
        parse_num(patch_str)?,
        prerelease,
    ))
}

fn compare_numeric_str(a: &str, b: &str) -> Ordering {
    let a_norm = a.trim_start_matches('0');
    let b_norm = b.trim_start_matches('0');
    a_norm.len().cmp(&b_norm.len()).then_with(|| a_norm.cmp(b_norm))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_iter = a.split('.');
    let mut b_iter = b.split('.');
    loop {
        match (a_iter.next(), b_iter.next()) {
            (Some(sa), Some(sb)) => {
                let a_num = sa.bytes().all(|ch| ch.is_ascii_digit());
                let b_num = sb.bytes().all(|ch| ch.is_ascii_digit());
                let ord = match (a_num, b_num) {
                    (true, true) => compare_numeric_str(sa, sb),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

/// Returns `true` if `candidate` is strictly newer than `current` according to SemVer 2.0
/// precedence (including prerelease < stable release).
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some((c_maj, c_min, c_pat, c_pre)), Some((n_maj, n_min, n_pat, n_pre))) =
        (parse_semver(current), parse_semver(candidate))
    else {
        return false;
    };

    match (n_maj, n_min, n_pat).cmp(&(c_maj, c_min, c_pat)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => match (c_pre, n_pre) {
            (Some(_), None) => true,
            (None, Some(_)) | (None, None) => false,
            (Some(cp), Some(np)) => compare_prerelease(&np, &cp) == Ordering::Greater,
        },
    }
}

/// FIPS 180-4 SHA-256 initial hash values.
const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// FIPS 180-4 SHA-256 round constants.
const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    let (words, _) = block.as_chunks::<4>();
    for (i, &chunk) in words.iter().enumerate() {
        w[i] = u32::from_be_bytes(chunk);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Computes the lowercase hex-encoded FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut state = SHA256_H0;

    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        sha256_compress(&mut state, block);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;

    if rem.len() < 56 {
        tail[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let (tail_blocks, _) = tail.as_chunks::<64>();
        sha256_compress(&mut state, &tail_blocks[0]);
    } else {
        tail[120..128].copy_from_slice(&bit_len.to_be_bytes());
        let (tail_blocks, _) = tail.as_chunks::<64>();
        sha256_compress(&mut state, &tail_blocks[0]);
        sha256_compress(&mut state, &tail_blocks[1]);
    }

    let mut out = String::with_capacity(64);
    for word in state {
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Verifies that `data`'s SHA-256 digest matches the first 64-hex-character token found in
/// `expected_hex` (e.g. `"<hash>  jietu.exe"` or raw `"<hash>"`), compared case-insensitively.
pub fn verify_sha256(data: &[u8], expected_hex: &str) -> Result<(), String> {
    let cleaned = expected_hex.trim_start_matches('\u{feff}');
    let expected = cleaned
        .split_whitespace()
        .find(|tok| tok.len() == 64 && tok.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "SHA-256 校验内容无效：未找到 64 位十六进制摘要".to_string())?;

    let actual = sha256_hex(data);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(format!(
            "SHA-256 校验不匹配（期望 {}，实际 {}）",
            expected.to_ascii_lowercase(),
            actual
        ));
    }
    Ok(())
}

/// Validates a GitHub `owner/repo` slug, rejecting path traversal, whitespace, or URL injection.
pub fn validate_repo_slug(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return Err(format!(
            "无效的 GitHub 仓库格式 \"{trimmed}\"，请使用 \"owner/repo\""
        ));
    }
    if owner.len() > 100 || repo.len() > 100 {
        return Err(format!("GitHub 仓库名称过长: \"{trimmed}\""));
    }
    if !owner
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(format!("无效的 GitHub 用户名/组织名: \"{owner}\""));
    }
    if repo == "."
        || repo == ".."
        || repo.contains("..")
        || !repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("无效的 GitHub 仓库名: \"{repo}\""));
    }
    Ok(format!("{owner}/{repo}"))
}

/// Validates that `bytes` looks like a Windows PE binary (`MZ` header and at least 64 KiB).
pub fn validate_pe_binary(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < MIN_PE_BYTES {
        return Err(format!(
            "下载的更新包体积过小（{} 字节，低于最小 PE 阈值 {} 字节）",
            bytes.len(),
            MIN_PE_BYTES
        ));
    }
    if &bytes[0..2] != b"MZ" {
        return Err("下载的文件不是有效的 Windows 可执行文件（缺少 MZ 头）".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpsUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!("无效的更新 URL: {trimmed}"));
    }

    if trimmed.len() < 8 || !trimmed[..8].eq_ignore_ascii_case("https://") {
        return Err(format!("安全策略仅允许 HTTPS 更新地址: {trimmed}"));
    }
    let rest = &trimmed[8..];
    let rest = rest.split('#').next().unwrap_or(rest);

    let split_idx = rest.find(['/', '?']);
    let (authority, path_and_query) = match split_idx {
        Some(idx) if rest.as_bytes()[idx] == b'/' => (&rest[..idx], rest[idx..].to_string()),
        Some(idx) => (&rest[..idx], format!("/{}", &rest[idx..])),
        None => (rest, "/".to_string()),
    };

    if authority.is_empty() || authority.contains('@') {
        return Err(format!("URL 缺少合法主机名: {trimmed}"));
    }

    let (host, port) = if let Some(bracket_end) = authority.rfind(']') {
        if !authority.starts_with('[') {
            return Err(format!("无效的 IPv6 主机名: {authority}"));
        }
        let host_part = &authority[..=bracket_end];
        let port_part = &authority[bracket_end + 1..];
        if port_part.is_empty() {
            (host_part.to_string(), 443)
        } else if let Some(p) = port_part.strip_prefix(':') {
            let parsed = p
                .parse::<u16>()
                .ok()
                .filter(|&v| v > 0)
                .ok_or_else(|| format!("无效的端口号: {p}"))?;
            (host_part.to_string(), parsed)
        } else {
            return Err(format!("无效的主机端口格式: {authority}"));
        }
    } else if let Some(colon) = authority.rfind(':') {
        let host_part = &authority[..colon];
        let port_str = &authority[colon + 1..];
        let parsed = port_str
            .parse::<u16>()
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| format!("无效的端口号: {port_str}"))?;
        (host_part.to_string(), parsed)
    } else {
        (authority.to_string(), 443)
    };

    if host.is_empty() {
        return Err(format!("URL 主机名为空: {trimmed}"));
    }

    Ok(ParsedHttpsUrl {
        host,
        port,
        path_and_query,
    })
}

fn resolve_redirect_url(current: &ParsedHttpsUrl, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() || loc.bytes().any(|b| b.is_ascii_control()) {
        return Err("重定向 Location 头无效".to_string());
    }
    if loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://") {
        let _ = parse_https_url(loc)?;
        return Ok(loc.to_string());
    }
    if let Some(rest) = loc.strip_prefix("//") {
        let candidate = format!("https://{rest}");
        let _ = parse_https_url(&candidate)?;
        return Ok(candidate);
    }
    if loc.contains("://") {
        return Err(format!("拒绝重定向到非 HTTPS 地址: {loc}"));
    }

    let port_suffix = if current.port == 443 {
        String::new()
    } else {
        format!(":{}", current.port)
    };
    let candidate = if loc.starts_with('/') {
        format!("https://{}{port_suffix}{loc}", current.host)
    } else {
        let base_path = current
            .path_and_query
            .split('?')
            .next()
            .unwrap_or("/");
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        format!("https://{}{port_suffix}{dir}{loc}", current.host)
    };
    let _ = parse_https_url(&candidate)?;
    Ok(candidate)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn query_header_string(request: *mut c_void, query_flag: u32) -> Result<String, String> {
    let mut byte_len: u32 = 0;
    unsafe {
        let _ = WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            None,
            &mut byte_len,
            std::ptr::null_mut(),
        );
    }
    if byte_len == 0 || byte_len > 16 * 1024 {
        return Err("响应缺少有效的重定向 Location 头".to_string());
    }

    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual_len = (buf.len() * 2) as u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            query_flag,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut actual_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取 HTTP 响应头失败: {e}"))?;
    }
    let chars = ((actual_len as usize) / 2).min(buf.len());
    let slice = &buf[..chars];
    let trimmed_len = slice
        .iter()
        .rposition(|&c| c != 0)
        .map_or(0, |idx| idx + 1);
    Ok(String::from_utf16_lossy(&slice[..trimmed_len]))
}

fn http_get_https_bytes(
    url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let initial = parse_https_url(url)?;
    let initial_host = initial.host.clone();

    let ua_wide = to_wide_null(&format!("AureSnap/{CURRENT_VERSION}"));
    let session_raw = unsafe {
        let h = WinHttpOpen(
            PCWSTR(ua_wide.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h.is_null() {
            WinHttpOpen(
                PCWSTR(ua_wide.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        } else {
            h
        }
    };
    let session = HInternetGuard::new(session_raw)
        .ok_or_else(|| "WinHttpOpen 初始化网络会话失败".to_string())?;

    unsafe {
        let _ = WinHttpSetTimeouts(
            session.raw(),
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
        );
    }

    let mut current_url = url.trim().to_string();

    for hop in 0..=MAX_REDIRECTS {
        let parsed = parse_https_url(&current_url)?;
        let host_wide = to_wide_null(&parsed.host);
        let connect_raw =
            unsafe { WinHttpConnect(session.raw(), PCWSTR(host_wide.as_ptr()), parsed.port, 0) };
        let connect = HInternetGuard::new(connect_raw)
            .ok_or_else(|| format!("无法连接到更新服务器 {}", parsed.host))?;

        let path_wide = to_wide_null(&parsed.path_and_query);
        let request_raw = unsafe {
            WinHttpOpenRequest(
                connect.raw(),
                w!("GET"),
                PCWSTR(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        let request = HInternetGuard::new(request_raw)
            .ok_or_else(|| format!("创建 HTTPS 请求失败: {}", parsed.host))?;

        // Handle redirects manually so every hop is strictly checked for HTTPS-only and capped.
        let policy_bytes = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        unsafe {
            WinHttpSetOption(
                Some(request.raw() as *const c_void),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&policy_bytes),
            )
            .map_err(|e| format!("设置 WinHTTP 重定向策略失败: {e}"))?;
        }

        if hop == 0 || parsed.host.eq_ignore_ascii_case(&initial_host) {
            for &(k, v) in headers {
                let header_line = format!("{k}: {v}\r\n");
                let header_utf16: Vec<u16> = header_line.encode_utf16().collect();
                unsafe {
                    WinHttpAddRequestHeaders(
                        request.raw(),
                        &header_utf16,
                        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                    )
                    .map_err(|e| format!("设置 HTTP 请求头 {k} 失败: {e}"))?;
                }
            }
        }

        unsafe {
            WinHttpSendRequest(request.raw(), None, None, 0, 0, 0)
                .map_err(|e| format!("发送更新请求失败: {e}"))?;
            WinHttpReceiveResponse(request.raw(), std::ptr::null_mut())
                .map_err(|e| format!("接收更新响应超时或失败: {e}"))?;
        }

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                request.raw(),
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status_code as *mut u32) as *mut c_void),
                &mut status_len,
                std::ptr::null_mut(),
            )
            .map_err(|e| format!("读取 HTTP 状态码失败: {e}"))?;
        }

        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err(format!("HTTPS 重定向次数超过上限（{MAX_REDIRECTS} 次）"));
            }
            let location = query_header_string(request.raw(), WINHTTP_QUERY_LOCATION)?;
            current_url = resolve_redirect_url(&parsed, &location)?;
            continue;
        }

        if !(200..300).contains(&status_code) {
            return Err(format!("更新服务器返回 HTTP {status_code}"));
        }

        let mut response_bytes = Vec::new();
        loop {
            let mut available: u32 = 0;
            unsafe {
                WinHttpQueryDataAvailable(request.raw(), &mut available)
                    .map_err(|e| format!("查询响应数据失败: {e}"))?;
            }
            if available == 0 {
                break;
            }
            let to_read = (available as usize).min(64 * 1024);
            if response_bytes.len().saturating_add(to_read) > max_bytes {
                return Err(format!(
                    "下载体积超出安全上限（最大 {} MiB）",
                    max_bytes / (1024 * 1024)
                ));
            }
            let mut chunk = vec![0u8; to_read];
            let mut bytes_read: u32 = 0;
            unsafe {
                WinHttpReadData(
                    request.raw(),
                    chunk.as_mut_ptr() as *mut c_void,
                    to_read as u32,
                    &mut bytes_read,
                )
                .map_err(|e| format!("读取响应数据失败: {e}"))?;
            }
            if bytes_read == 0 {
                break;
            }
            response_bytes.extend_from_slice(&chunk[..bytes_read as usize]);
        }

        return Ok(response_bytes);
    }

    Err(format!("HTTPS 重定向次数超过上限（{MAX_REDIRECTS} 次）"))
}

fn normalize_version_string(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if parse_semver(trimmed).is_none() {
        return Err(format!("无效的版本号格式: \"{trimmed}\""));
    }
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Ok(normalized.to_string())
}

/// Parses a GitHub Releases `/releases/latest` JSON payload into [`UpdateInfo`].
///
/// Prefers `AureSnap.exe`, then legacy `HGPrism.exe` and `jietu.exe`, then
/// the first `.exe` asset for backwards compatibility, and pairs it with a matching
/// `.sha256` asset if present.
pub fn parse_github_release_json(body: &str) -> Result<UpdateInfo, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|e| format!("解析 GitHub Release JSON 失败: {e}"))?;

    let tag = root
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub Release 缺少 tag_name 字段".to_string())?;
    let version = normalize_version_string(tag)?;

    let notes = root
        .get("body")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let html_url = root
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let assets = root
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "GitHub Release 缺少 assets 列表".to_string())?;

    let mut preferred_exe: Option<(String, String, Option<String>)> = None;
    let mut prism_exe = None;
    let mut legacy_exe: Option<(String, String, Option<String>)> = None;
    let mut fallback_exe: Option<(String, String, Option<String>)> = None;
    let mut sha_assets: Vec<(String, String)> = Vec::new();

    for asset in assets {
        let Some(name) = asset
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(url) = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let digest_hex = asset
            .get("digest")
            .and_then(|v| v.as_str())
            .and_then(|d| d.trim().strip_prefix("sha256:"))
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string);

        let lower = name.to_ascii_lowercase();
        if lower == "auresnap.exe" {
            preferred_exe = Some((name.to_string(), url.to_string(), digest_hex));
        } else if lower == "hgprism.exe" {
            prism_exe = Some((name.to_string(), url.to_string(), digest_hex));
        } else if lower == "jietu.exe" {
            legacy_exe = Some((name.to_string(), url.to_string(), digest_hex));
        } else if lower.ends_with(".exe") && fallback_exe.is_none() {
            fallback_exe = Some((name.to_string(), url.to_string(), digest_hex));
        } else if lower.ends_with(".sha256") {
            sha_assets.push((name.to_string(), url.to_string()));
        }
    }

    let (exe_name, download_url, sha256_hex) = preferred_exe
        .or(prism_exe)
        .or(legacy_exe)
        .or(fallback_exe)
        .ok_or_else(|| "GitHub Release 中未找到 Windows .exe 安装文件".to_string())?;

    let _ = parse_https_url(&download_url)?;

    let expected_sha_name = format!("{exe_name}.sha256");
    let sha256_url = sha_assets
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(&expected_sha_name))
        .or_else(|| {
            sha_assets
                .iter()
                .find(|(n, _)| n.to_ascii_lowercase().ends_with(".exe.sha256"))
        })
        .or_else(|| {
            if sha_assets.len() == 1 {
                sha_assets.first()
            } else {
                None
            }
        })
        .map(|(_, url)| url.clone());

    if let Some(ref url) = sha256_url {
        let _ = parse_https_url(url)?;
    }

    Ok(UpdateInfo {
        version,
        notes,
        download_url,
        sha256_url,
        sha256_hex,
        html_url,
    })
}

/// Parses a custom update manifest JSON payload:
/// `{ "version", "download_url", "sha256"?, "sha256_url"?, "notes"?, "html_url"? }`.
pub fn parse_manifest_json(body: &str) -> Result<UpdateInfo, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|e| format!("解析更新清单 JSON 失败: {e}"))?;

    let raw_version = root
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少 version 字段".to_string())?;
    let version = normalize_version_string(raw_version)?;

    let download_url = root
        .get("download_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少 download_url 字段".to_string())?
        .to_string();
    let _ = parse_https_url(&download_url)?;

    let sha256_hex = root
        .get("sha256")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let sha256_url = root
        .get("sha256_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref url) = sha256_url {
        let _ = parse_https_url(url)?;
    }

    let notes = root
        .get("notes")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let html_url = root
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    Ok(UpdateInfo {
        version,
        notes,
        download_url,
        sha256_url,
        sha256_hex,
        html_url,
    })
}

/// Checks for an available update using either `config.update_manifest_url` or
/// `config.update_repo` (`owner/repo` on GitHub Releases).
pub fn check_for_updates(config: &AppConfig) -> Result<UpdateCheckOutcome, String> {
    let manifest_url = config.update_manifest_url.trim();
    let repo = config.update_repo.trim();

    let info = if !manifest_url.is_empty() {
        let bytes = http_get_https_bytes(
            manifest_url,
            &[("Accept", "application/json")],
            MAX_METADATA_BYTES,
        )?;
        let text = String::from_utf8_lossy(&bytes);
        parse_manifest_json(&text)?
    } else if !repo.is_empty() {
        let slug = validate_repo_slug(repo)?;
        let api_url = format!("https://api.github.com/repos/{slug}/releases/latest");
        let bytes = http_get_https_bytes(
            &api_url,
            &[("Accept", "application/vnd.github+json")],
            MAX_METADATA_BYTES,
        )?;
        let text = String::from_utf8_lossy(&bytes);
        parse_github_release_json(&text)?
    } else {
        return Ok(UpdateCheckOutcome::NotConfigured);
    };

    if is_newer_version(CURRENT_VERSION, &info.version) {
        Ok(UpdateCheckOutcome::Available(info))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
        })
    }
}

fn append_path_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn write_and_flush_file(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut file =
        File::create(path).map_err(|e| format!("创建临时更新文件失败 ({}): {e}", path.display()))?;
    if let Err(e) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!("写入临时更新文件失败 ({}): {e}", path.display()));
    }
    Ok(())
}

/// Atomically swaps `exe_path` with `new_path` via `old_path`, rolling back if the second rename fails.
fn swap_in_new_binary(exe_path: &Path, new_path: &Path, old_path: &Path) -> Result<(), String> {
    if old_path.exists() {
        if let Err(e) = fs::remove_file(old_path) {
            let _ = fs::remove_file(new_path);
            return Err(format!("清理旧版备份文件失败: {e}"));
        }
    }

    if let Err(e) = fs::rename(exe_path, old_path) {
        let _ = fs::remove_file(new_path);
        return Err(format!("备份当前程序文件失败: {e}"));
    }

    if let Err(e) = fs::rename(new_path, exe_path) {
        let _ = fs::rename(old_path, exe_path);
        let _ = fs::remove_file(new_path);
        return Err(format!("替换新版本程序失败，已自动回滚: {e}"));
    }

    Ok(())
}

/// Rolls back `exe_path` from `old_path` after a failed post-swap launch.
fn rollback_swapped_binary(exe_path: &Path, new_path: &Path, old_path: &Path) {
    let _ = fs::rename(exe_path, new_path);
    let _ = fs::rename(old_path, exe_path);
    let _ = fs::remove_file(new_path);
}

/// Downloads the update executable over HTTPS, verifies PE header and optional SHA-256 digest,
/// atomically swaps the current executable on NTFS with automatic rollback, and spawns the new
/// executable with `--wait-old-pid <current_pid>`.
pub fn download_and_apply_update(info: &UpdateInfo) -> Result<(), String> {
    if info.sha256_hex.is_none() && info.sha256_url.is_none() {
        return Err("更新缺少 SHA-256 校验信息，已停止下载安装。".into());
    }
    let bytes = http_get_https_bytes(&info.download_url, &[], MAX_BINARY_BYTES)?;
    validate_pe_binary(&bytes)?;

    if let Some(ref expected) = info.sha256_hex {
        verify_sha256(&bytes, expected)?;
    } else if let Some(ref sha_url) = info.sha256_url {
        let sha_bytes = http_get_https_bytes(sha_url, &[], MAX_METADATA_BYTES)?;
        let sha_text = String::from_utf8_lossy(&sha_bytes);
        verify_sha256(&bytes, &sha_text)?;
    }

    let exe_path =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {e}"))?;
    let new_path = append_path_suffix(&exe_path, ".new");
    let old_path = append_path_suffix(&exe_path, ".old");

    write_and_flush_file(&new_path, &bytes)?;
    swap_in_new_binary(&exe_path, &new_path, &old_path)?;

    let spawn_result = Command::new(&exe_path)
        .arg("--wait-old-pid")
        .arg(std::process::id().to_string())
        .spawn();

    if let Err(e) = spawn_result {
        rollback_swapped_binary(&exe_path, &new_path, &old_path);
        return Err(format!("启动新版本失败，已自动回滚到原版本: {e}"));
    }

    Ok(())
}

/// Extracts a `--wait-old-pid <u32>` (or `--wait-old-pid=<u32>`) process ID from CLI arguments.
pub fn parse_wait_pid_from_args<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if s == "--wait-old-pid" {
            let next = iter.next()?;
            let pid = next.as_ref().trim().parse::<u32>().ok()?;
            return (pid > 0).then_some(pid);
        }
        if let Some(rest) = s.strip_prefix("--wait-old-pid=") {
            let pid = rest.trim().parse::<u32>().ok()?;
            return (pid > 0).then_some(pid);
        }
    }
    None
}

fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
    if let Ok(raw) = handle {
        if !raw.is_invalid() {
            let guard = ProcessHandleGuard(raw);
            unsafe {
                let _ = WaitForSingleObject(guard.0, timeout_ms);
            }
            thread::sleep(Duration::from_millis(150));
        }
    }
}

fn remove_file_with_retries(path: &Path, attempts: usize) {
    if !path.exists() {
        return;
    }
    for attempt in 0..attempts {
        if fs::remove_file(path).is_ok() || !path.exists() {
            return;
        }
        if attempt + 1 < attempts {
            thread::sleep(Duration::from_millis(150));
        }
    }
}

/// Waits for the previous process PID when launched with `--wait-old-pid <pid>`,
/// then silently removes any leftover `<current_exe>.old` and `<current_exe>.new` files.
pub fn cleanup_old_binary_and_wait_arg() {
    let waited = if let Some(old_pid) = parse_wait_pid_from_args(std::env::args()) {
        wait_for_process_exit(old_pid, WAIT_OLD_PID_TIMEOUT_MS);
        true
    } else {
        false
    };

    if let Ok(exe_path) = std::env::current_exe() {
        let attempts = if waited { 6 } else { 2 };
        let old_path = append_path_suffix(&exe_path, ".old");
        let new_path = append_path_suffix(&exe_path, ".new");
        remove_file_with_retries(&old_path, attempts);
        remove_file_with_retries(&new_path, attempts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_semver_valid_and_invalid() {
        assert_eq!(parse_semver("1.0.0"), Some((1, 0, 0, None)));
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3, None)));
        assert_eq!(parse_semver("V2.10.45"), Some((2, 10, 45, None)));
        assert_eq!(
            parse_semver("1.0.0-rc.1"),
            Some((1, 0, 0, Some("rc.1".to_string())))
        );
        assert_eq!(
            parse_semver("v1.0.0-beta.2+20261211"),
            Some((1, 0, 0, Some("beta.2".to_string())))
        );

        assert_eq!(parse_semver(""), None);
        assert_eq!(parse_semver("1.0"), None);
        assert_eq!(parse_semver("1.0.0.0"), None);
        assert_eq!(parse_semver("vv1.0.0"), None);
        assert_eq!(parse_semver("1.0.0-"), None);
        assert_eq!(parse_semver("1.0.0+"), None);
        assert_eq!(parse_semver("abc"), None);
        assert_eq!(parse_semver("1.-2.3"), None);
    }

    #[test]
    fn is_newer_version_ordering_and_prerelease() {
        assert!(is_newer_version("1.0.0", "v1.0.1"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0.1", "1.0.0"));
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0-rc.1"));
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0-rc.2"));
        assert!(is_newer_version("1.0.0-rc.2", "1.0.0-rc.10"));
        assert!(is_newer_version("1.0.0-alpha", "1.0.0-alpha.1"));
        assert!(is_newer_version("1.9.9", "2.0.0"));
        assert!(!is_newer_version("invalid", "1.0.1"));
        assert!(!is_newer_version("1.0.0", "invalid"));
    }

    #[test]
    fn sha256_hex_matches_official_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn verify_sha256_accepts_sha256sum_format_and_rejects_mismatch() {
        let line =
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  jietu.exe\r\n";
        assert!(verify_sha256(b"abc", line).is_ok());

        let bom_line =
            "\u{feff}ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *jietu.exe";
        assert!(verify_sha256(b"abc", bom_line).is_ok());

        let bsd_line =
            "SHA256 (jietu.exe) = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(b"abc", bsd_line).is_ok());

        assert!(verify_sha256(b"abd", line).is_err());
        assert!(verify_sha256(b"abc", "not-a-valid-hash").is_err());
    }

    #[test]
    fn missing_checksum_stops_before_download() {
        let info = parse_manifest_json(
            r#"{"version":"1.2.2","download_url":"https://example.org/app.exe"}"#,
        )
        .unwrap();
        assert!(download_and_apply_update(&info)
            .unwrap_err()
            .contains("SHA-256"));
    }

    #[test]
    fn parse_github_release_json_picks_windows_exe_and_sha256() {
        let sample = r#"{
            "tag_name": "v1.0.1",
            "body": "Bug fixes and improvements",
            "html_url": "https://github.com/owner/jietu/releases/tag/v1.0.1",
            "assets": [
                {
                    "name": "jietu-linux-x86_64.tar.gz",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/jietu-linux-x86_64.tar.gz"
                },
                {
                    "name": "other-helper.exe",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/other-helper.exe"
                },
                {
                    "name": "jietu.exe",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe"
                },
                {
                    "name": "HGPrism.exe",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/HGPrism.exe"
                },
                {
                    "name": "HGPrism.exe.sha256",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/HGPrism.exe.sha256"
                }
            ]
        }"#;

        let info = parse_github_release_json(sample).expect("parse github release");
        assert_eq!(info.version, "1.0.1");
        assert_eq!(info.notes, "Bug fixes and improvements");
        assert_eq!(
            info.download_url,
            "https://github.com/owner/jietu/releases/download/v1.0.1/HGPrism.exe"
        );
        assert_eq!(
            info.sha256_url.as_deref(),
            Some("https://github.com/owner/jietu/releases/download/v1.0.1/HGPrism.exe.sha256")
        );
        assert_eq!(info.sha256_hex, None);
        assert_eq!(
            info.html_url,
            "https://github.com/owner/jietu/releases/tag/v1.0.1"
        );

        let current = r#"{
            "tag_name": "v1.7.0",
            "assets": [
                {"name":"HGPrism.exe","browser_download_url":"https://example.com/HGPrism.exe"},
                {"name":"HGPrism.exe.sha256","browser_download_url":"https://example.com/HGPrism.exe.sha256"},
                {"name":"AureSnap.exe","browser_download_url":"https://example.com/AureSnap.exe"},
                {"name":"AureSnap.exe.sha256","browser_download_url":"https://example.com/AureSnap.exe.sha256"}
            ]
        }"#;
        let info = parse_github_release_json(current).unwrap();
        assert_eq!(info.download_url, "https://example.com/AureSnap.exe");
        assert_eq!(
            info.sha256_url.as_deref(),
            Some("https://example.com/AureSnap.exe.sha256")
        );

        // Fall back to jietu.exe when both newer names are absent.
        let legacy_sample = r#"{
            "tag_name": "v1.0.1",
            "assets": [
                {
                    "name": "other-helper.exe",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/other-helper.exe"
                },
                {
                    "name": "jietu.exe",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe"
                },
                {
                    "name": "jietu.exe.sha256",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe.sha256"
                }
            ]
        }"#;
        let legacy_info = parse_github_release_json(legacy_sample).expect("parse legacy release");
        assert_eq!(
            legacy_info.download_url,
            "https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe"
        );
        assert_eq!(
            legacy_info.sha256_url.as_deref(),
            Some("https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe.sha256")
        );

        let no_exe = r#"{
            "tag_name": "v1.0.2",
            "assets": [
                {
                    "name": "jietu-linux.tar.gz",
                    "browser_download_url": "https://github.com/owner/jietu/releases/download/v1.0.2/jietu-linux.tar.gz"
                }
            ]
        }"#;
        assert!(parse_github_release_json(no_exe).is_err());

        let http_asset = r#"{
            "tag_name": "v1.0.3",
            "assets": [
                {
                    "name": "HGPrism.exe",
                    "browser_download_url": "http://insecure.example.com/HGPrism.exe"
                }
            ]
        }"#;
        assert!(parse_github_release_json(http_asset).is_err());
    }

    #[test]
    fn parse_manifest_json_valid_and_missing_fields() {
        let valid = r#"{
            "version": "v1.1.0",
            "download_url": "https://releases.example.com/jietu-1.1.0.exe",
            "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "notes": "Added custom manifest support",
            "html_url": "https://releases.example.com/changelog"
        }"#;

        let info = parse_manifest_json(valid).expect("parse manifest");
        assert_eq!(info.version, "1.1.0");
        assert_eq!(
            info.download_url,
            "https://releases.example.com/jietu-1.1.0.exe"
        );
        assert_eq!(
            info.sha256_hex.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(info.sha256_url, None);
        assert_eq!(info.notes, "Added custom manifest support");
        assert_eq!(info.html_url, "https://releases.example.com/changelog");

        assert!(parse_manifest_json(r#"{"download_url":"https://example.com/a.exe"}"#).is_err());
        assert!(parse_manifest_json(r#"{"version":"1.1.0"}"#).is_err());
        assert!(parse_manifest_json(
            r#"{"version":"1.1.0","download_url":"http://example.com/a.exe"}"#
        )
        .is_err());
    }

    #[test]
    fn validate_repo_slug_accepts_valid_and_rejects_injection() {
        assert_eq!(
            validate_repo_slug("owner/jietu").as_deref(),
            Ok("owner/jietu")
        );
        assert_eq!(
            validate_repo_slug("  my-org_1/jietu.rs  ").as_deref(),
            Ok("my-org_1/jietu.rs")
        );

        assert!(validate_repo_slug("../evil").is_err());
        assert!(validate_repo_slug("owner/..").is_err());
        assert!(validate_repo_slug("owner/a..b").is_err());
        assert!(validate_repo_slug("owner jietu").is_err());
        assert!(validate_repo_slug("owner/jietu/extra").is_err());
        assert!(validate_repo_slug("only-owner").is_err());
        assert!(validate_repo_slug("owner/repo?foo=1").is_err());
        assert!(validate_repo_slug("https://github.com/owner/jietu").is_err());
    }

    #[test]
    fn validate_pe_binary_checks_magic_and_size() {
        let mut valid_pe = vec![0u8; MIN_PE_BYTES];
        valid_pe[0] = b'M';
        valid_pe[1] = b'Z';
        assert!(validate_pe_binary(&valid_pe).is_ok());

        let html = b"<!DOCTYPE html><html><body>404 Not Found</body></html>";
        assert!(validate_pe_binary(html).is_err());

        let mut large_html = vec![b' '; MIN_PE_BYTES];
        large_html[..6].copy_from_slice(b"<html>");
        assert!(validate_pe_binary(&large_html).is_err());

        let tiny_mz = vec![b'M', b'Z', 0, 0];
        assert!(validate_pe_binary(&tiny_mz).is_err());
    }

    #[test]
    fn parse_wait_pid_from_args_handles_both_forms() {
        assert_eq!(
            parse_wait_pid_from_args(["jietu.exe", "--wait-old-pid", "4242"]),
            Some(4242)
        );
        assert_eq!(
            parse_wait_pid_from_args(["jietu.exe", "--wait-old-pid=9876"]),
            Some(9876)
        );
        assert_eq!(parse_wait_pid_from_args(["jietu.exe", "--wait-old-pid"]), None);
        assert_eq!(
            parse_wait_pid_from_args(["jietu.exe", "--wait-old-pid", "0"]),
            None
        );
        assert_eq!(
            parse_wait_pid_from_args(["jietu.exe", "--wait-old-pid", "abc"]),
            None
        );
        assert_eq!(parse_wait_pid_from_args(["jietu.exe"]), None);
    }

    #[test]
    fn https_url_and_redirect_resolution_enforce_https_only() {
        let cur = parse_https_url("https://github.com/owner/jietu/releases/download/v1.0.1/jietu.exe")
            .expect("valid https url");
        assert_eq!(cur.host, "github.com");
        assert_eq!(cur.port, 443);

        assert!(parse_https_url("http://github.com/owner/jietu").is_err());
        assert!(parse_https_url("https://user@github.com/a").is_err());

        let r1 = resolve_redirect_url(
            &cur,
            "https://objects.githubusercontent.com/github-production-release-asset/123?sig=abc",
        )
        .expect("allow https redirect");
        assert!(r1.starts_with("https://objects.githubusercontent.com/"));

        let r2 = resolve_redirect_url(&cur, "/new/path/jietu.exe").expect("relative redirect");
        assert_eq!(r2, "https://github.com/new/path/jietu.exe");

        assert!(resolve_redirect_url(&cur, "http://evil.example.com/jietu.exe").is_err());
    }

    #[test]
    fn swap_and_rollback_binary_files_preserves_original_on_failure() {
        let dir = std::env::temp_dir().join(format!("jietu_updater_swap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let exe_path = dir.join("jietu.exe");
        let new_path = append_path_suffix(&exe_path, ".new");
        let old_path = append_path_suffix(&exe_path, ".old");

        fs::write(&exe_path, b"OLD_VERSION").expect("write old");
        fs::write(&new_path, b"NEW_VERSION").expect("write new");

        swap_in_new_binary(&exe_path, &new_path, &old_path).expect("swap succeeds");
        assert_eq!(fs::read(&exe_path).expect("read swapped"), b"NEW_VERSION");
        assert_eq!(fs::read(&old_path).expect("read backup"), b"OLD_VERSION");
        assert!(!new_path.exists());

        rollback_swapped_binary(&exe_path, &new_path, &old_path);
        assert_eq!(fs::read(&exe_path).expect("read restored"), b"OLD_VERSION");
        assert!(!old_path.exists());
        assert!(!new_path.exists());

        // If new_path is missing, second rename fails and original exe is restored automatically.
        assert!(swap_in_new_binary(&exe_path, &new_path, &old_path).is_err());
        assert_eq!(fs::read(&exe_path).expect("read auto-rolled-back"), b"OLD_VERSION");
        assert!(!old_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_for_updates_returns_not_configured_when_empty() {
        let cfg = AppConfig {
            update_repo: String::new(),
            update_manifest_url: String::new(),
            ..Default::default()
        };
        assert_eq!(
            check_for_updates(&cfg).expect("not configured"),
            UpdateCheckOutcome::NotConfigured
        );
    }
}
