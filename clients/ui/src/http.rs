//! Minimal HTTPS for the UI's own calls (API key check, cloud spoken replies):
//! Windows uses WinHTTP (through the existing `windows` crate); other systems
//! use `curl` started at run time, with the request headers on its stdin
//! config (`-K -`), so a key never appears in arguments, files or logs.
//! Only the status code and the response body come back.

/// A response: HTTP status (None: no answer) and body bytes.
pub struct Response {
    pub status: Option<u16>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        matches!(self.status, Some(200..=299))
    }
}

/// GET `url` with `headers` (name, value). The status is None on any
/// network error.
pub fn get(url: &str, headers: &[(String, String)]) -> Response {
    request("GET", url, headers, None)
}

/// POST `body` (JSON) to `url` with `headers`.
pub fn post(url: &str, headers: &[(String, String)], body: &[u8]) -> Response {
    request("POST", url, headers, Some(body))
}

#[cfg(windows)]
fn request(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>) -> Response {
    win::request(method, url, headers, body)
}

#[cfg(not(windows))]
fn request(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>) -> Response {
    curl::request(method, url, headers, body)
}

/// Split an absolute URL into (scheme, host, port, path+query). None for
/// anything that is not http(s) with a host. Used by the Windows WinHTTP
/// path and the tests.
#[cfg_attr(not(windows), allow(dead_code))]
/// anything that is not http(s) with a host.
fn split_url(url: &str) -> Option<(&str, &str, u16, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "https" => "https",
        "http" => "http",
        _ => return None,
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(default_port);
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, p.parse().ok().unwrap_or(default_port))
    } else {
        (authority, default_port)
    };
    if host.is_empty() {
        return None;
    }
    let path = if path.starts_with('?') {
        &url[url.len() - path.len() - 1..]
    } else {
        path
    };
    Some((scheme, host, port, path))
}

#[cfg(windows)]
mod win {
    use super::Response;
    use windows::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_NO_PROXY,
        WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn request(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>) -> Response {
        let none = Response {
            status: None,
            body: Vec::new(),
        };
        let Some((scheme, host, port, path)) = super::split_url(url) else {
            return none;
        };
        // SAFETY: every handle opened here is closed before returning; wide
        // strings outlive the calls that read them.
        unsafe {
            let session = WinHttpOpen(
                PCWSTR(wide("Freefall").as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session.is_null() {
                return none;
            }
            let _ = WinHttpSetTimeouts(session, 5000, 5000, 5000, 20000);
            let connect = WinHttpConnect(session, PCWSTR(wide(host).as_ptr()), port, 0);
            if connect.is_null() {
                let _ = WinHttpCloseHandle(session);
                return none;
            }
            let flags = if scheme == "https" {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let request = WinHttpOpenRequest(
                connect,
                PCWSTR(wide(method).as_ptr()),
                PCWSTR(wide(path).as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            if request.is_null() {
                let _ = WinHttpCloseHandle(connect);
                let _ = WinHttpCloseHandle(session);
                return none;
            }
            // Headers as one CRLF-joined block. The key is in memory only.
            let mut block = String::new();
            for (k, v) in headers {
                if k.contains('\r') || k.contains('\n') || v.contains('\r') || v.contains('\n') {
                    continue; // never inject a header
                }
                block.push_str(k);
                block.push_str(": ");
                block.push_str(v);
                block.push_str("\r\n");
            }
            if !block.is_empty() {
                let w = wide(&block);
                let _ = WinHttpAddRequestHeaders(request, &w[..w.len() - 1], WINHTTP_ADDREQ_FLAG_ADD);
            }
            let sent = WinHttpSendRequest(
                request,
                None,
                body.map(|b| b.as_ptr() as *const core::ffi::c_void),
                body.map(|b| b.len() as u32).unwrap_or(0),
                body.map(|b| b.len() as u32).unwrap_or(0),
                0,
            );
            if sent.is_err() || WinHttpReceiveResponse(request, std::ptr::null_mut()).is_err() {
                let _ = WinHttpCloseHandle(request);
                let _ = WinHttpCloseHandle(connect);
                let _ = WinHttpCloseHandle(session);
                return none;
            }
            let mut status: u32 = 0;
            let mut len = std::mem::size_of::<u32>() as u32;
            let q = WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut core::ffi::c_void),
                &mut len,
                std::ptr::null_mut(),
            );
            let status = if q.is_ok() { Some(status as u16) } else { None };
            let mut body_out = Vec::new();
            let mut buf = [0u8; 16 * 1024];
            let mut cap = 8 * 1024 * 1024usize;
            loop {
                let mut got: u32 = 0;
                if WinHttpReadData(
                    request,
                    buf.as_mut_ptr() as *mut core::ffi::c_void,
                    buf.len() as u32,
                    &mut got,
                )
                .is_err()
                    || got == 0
                {
                    break;
                }
                if body_out.len() + got as usize > cap {
                    cap = body_out.len() + got as usize;
                    if cap > 64 * 1024 * 1024 {
                        break;
                    }
                }
                body_out.extend_from_slice(&buf[..got as usize]);
            }
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            Response { status, body: body_out }
        }
    }

    // Keep the URL constants linked (WinHttpConnect takes the port number).
    #[allow(dead_code)]
    const _PORTS: (u16, u16) = (INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT);
    #[allow(dead_code)]
    fn _unused(_: URL_COMPONENTS, _: unsafe extern "system" fn() -> i32) {
        let _ = (WinHttpCrackUrl, PCWSTR::null());
    }
}

#[cfg(not(windows))]
mod curl {
    use super::Response;
    use std::io::Write;
    use std::process::{Command, Stdio};

    /// `curl` with its config on stdin: headers never appear in the process
    /// arguments (`-K -`), and the body is written to a temporary file that
    /// is removed after reading. A `--proto` guard keeps it to http(s);
    /// redirects are followed only to http(s) too.
    pub fn request(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>) -> Response {
        let none = Response {
            status: None,
            body: Vec::new(),
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return none;
        }
        let tmp = std::env::temp_dir().join(format!(
            "freefall-http-{}-{}.out",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let body_tmp = tmp.with_extension("in");
        if let Some(b) = body
            && std::fs::write(&body_tmp, b).is_err()
        {
            return none;
        }
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let mut config = String::new();
        config.push_str(&format!("url = {}\n", quote(url)));
        config.push_str(&format!("request = {}\n", quote(method)));
        config.push_str(&format!("output = {}\n", quote(&tmp.display().to_string())));
        config.push_str("silent\nshow-error\nlocation\nmax-redirs = 5\n");
        config.push_str("proto = \"=http,https\"\nproto-redir = \"=http,https\"\n");
        config.push_str("connect-timeout = 5\nmax-time = 30\n");
        for (k, v) in headers {
            if k.contains('\r') || k.contains('\n') || v.contains('\r') || v.contains('\n') {
                continue;
            }
            config.push_str(&format!("header = {}\n", quote(&format!("{k}: {v}"))));
        }
        if body.is_some() {
            config.push_str(&format!(
                "data-binary = {}\n",
                quote(&format!("@{}", body_tmp.display()))
            ));
        }
        let mut child = match Command::new("curl")
            .args(["-K", "-", "-w", "%{http_code}"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                let _ = std::fs::remove_file(&body_tmp);
                return none;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(config.as_bytes());
        }
        let out = child.wait_with_output();
        let _ = std::fs::remove_file(&body_tmp);
        let Ok(out) = out else {
            let _ = std::fs::remove_file(&tmp);
            return none;
        };
        let code = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|c| *c > 0);
        let body_out = std::fs::read(&tmp).unwrap_or_default();
        let _ = std::fs::remove_file(&tmp);
        Response {
            status: code,
            body: body_out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_into_scheme_host_port_and_path() {
        assert_eq!(
            split_url("https://api.openai.com/v1/models"),
            Some(("https", "api.openai.com", 443, "/v1/models"))
        );
        assert_eq!(
            split_url("http://127.0.0.1:8080/v1/key?x=1"),
            Some(("http", "127.0.0.1", 8080, "/v1/key?x=1"))
        );
        assert_eq!(split_url("https://gw.example"), Some(("https", "gw.example", 443, "/")));
        assert_eq!(split_url("https://[::1]:9443/v1"), Some(("https", "::1", 9443, "/v1")));
        assert_eq!(split_url("ftp://x/y"), None);
        assert_eq!(split_url("https://u:p@x/y"), None);
        assert_eq!(split_url("not a url"), None);
        assert!(
            Response {
                status: Some(200),
                body: vec![]
            }
            .ok()
        );
        assert!(
            !Response {
                status: Some(401),
                body: vec![]
            }
            .ok()
        );
        assert!(
            !Response {
                status: None,
                body: vec![]
            }
            .ok()
        );
    }
}
