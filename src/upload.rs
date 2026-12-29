//! Uploading to an image host described by a ShareX custom uploader (.sxcu) file. curl does
//! the transfer, so flare needs no TLS stack of its own.

use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// A ShareX custom uploader.
#[derive(Debug)]
pub struct Uploader {
    conf: Value,
    /// written for ShareX 13.7.1 or older, which used `$json:url$` instead of `{json:url}`
    legacy: bool,
}

pub fn config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let config = std::env::var("XDG_CONFIG_HOME").unwrap_or(format!("{home}/.config"));
    Path::new(&config).join("flare/uploader.sxcu")
}

impl Uploader {
    pub fn load_from(path: &Path) -> Result<Uploader, String> {
        Uploader::parse(&std::fs::read_to_string(path).map_err(|e| format!("uploader.sxcu: {e}"))?)
    }

    /// What to call the host.
    pub fn name(&self) -> String {
        let address = self.text("RequestURL").split('/').nth(2).unwrap_or("");
        Some(self.text("Name")).filter(|n| !n.is_empty()).unwrap_or(address).into()
    }

    pub fn parse(s: &str) -> Result<Uploader, String> {
        let conf: Value = serde_json::from_str(s.trim_start_matches('\u{feff}')).map_err(|e| format!("uploader.sxcu: {e}"))?;
        let version: Vec<u32> = conf["Version"].as_str().unwrap_or("").split('.').map_while(|n| n.parse().ok()).collect();
        let up = Uploader { legacy: version <= vec![13, 7, 1], conf };
        // without a scheme curl would fall back to plain http and leak the token
        let url = up.text("RequestURL");
        if !is_url(url) {
            return Err("uploader.sxcu: RequestURL must start with https://".into());
        }
        match up.text("Body") {
            "" | "MultipartFormData" | "Binary" => Ok(up),
            b => Err(format!("uploader.sxcu: Body \"{b}\" can't carry an image")),
        }
    }

    fn text(&self, key: &str) -> &str {
        self.conf[key].as_str().unwrap_or("")
    }

    /// The name/value pairs under `key`, with their syntax expanded.
    fn pairs(&self, key: &str, file: &str) -> Result<Vec<(String, String)>, String> {
        let Some(map) = self.conf[key].as_object() else { return Ok(vec![]) };
        map.iter()
            .map(|(k, v)| {
                let v = v.as_str().map_or_else(|| v.to_string(), String::from);
                Ok((k.clone(), self.expand(&v, file, None)?))
            })
            .collect()
    }

    /// Fill in ShareX's `{function:argument}` syntax. `response` is there once the host has replied.
    fn expand(&self, template: &str, file: &str, response: Option<&str>) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = template.chars();
        while let Some(c) = chars.next() {
            let close = match c {
                '\\' => {
                    out.extend(chars.next());
                    continue;
                }
                '{' => '}',
                '$' if self.legacy => '$',
                _ => {
                    out.push(c);
                    continue;
                }
            };
            let mut call = String::new();
            loop {
                match chars.next() {
                    Some('\\') => call.extend(chars.next()),
                    Some(c) if c == close => break,
                    Some(c) => call.push(c),
                    None => return Err(format!("uploader.sxcu: missing {close} in \"{template}\"")),
                }
            }
            let (name, arg) = call.split_once(':').unwrap_or((&call, ""));
            match (name.to_ascii_lowercase().as_str(), response) {
                ("filename", _) => out.push_str(file),
                ("base64", _) => out.push_str(&base64(arg.as_bytes())),
                ("random", _) => {
                    let options: Vec<&str> = arg.split('|').collect();
                    let now = chrono::Local::now().timestamp_subsec_micros() as usize;
                    out.push_str(options[now % options.len()]);
                }
                ("response", Some(r)) => out.push_str(r.trim()),
                ("json", Some(r)) => out.push_str(&json_path(r, arg).ok_or(format!("no \"{arg}\" in the host's reply"))?),
                _ => return Err(format!("uploader.sxcu: {{{name}}} is not supported here")),
            }
        }
        Ok(out)
    }

    /// The request as a curl config file.
    fn request(&self, image: &Path, file: &str) -> Result<String, String> {
        let mut url = self.expand(self.text("RequestURL"), file, None)?;
        for (k, v) in self.pairs("Parameters", file)? {
            let sep = if url.contains('?') { '&' } else { '?' };
            url += &format!("{sep}{}={}", percent(&k), percent(&v));
        }
        // RequestType is what old ShareX versions called it
        let method = [self.text("RequestMethod"), self.text("RequestType"), "POST"].into_iter().find(|m| !m.is_empty());
        let mut opts = vec![
            ("url", url),
            ("request", method.unwrap_or_default().to_uppercase()),
            ("user-agent", concat!("flare/", env!("CARGO_PKG_VERSION")).into()),
        ];
        let headers = self.pairs("Headers", file)?;
        let typed = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        opts.extend(headers.into_iter().map(|(k, v)| ("header", format!("{k}: {v}"))));
        let image = image.display();
        if self.text("Body") == "Binary" {
            if !typed {
                opts.push(("header", "Content-Type: image/png".into()));
            }
            opts.push(("data-binary", format!("@{image}")));
        } else {
            opts.extend(self.pairs("Arguments", file)?.into_iter().map(|(k, v)| ("form-string", format!("{k}={v}"))));
            let field = Some(self.text("FileFormName")).filter(|f| !f.is_empty()).unwrap_or("file");
            opts.push(("form", format!("{field}=@\"{image}\";filename=\"{file}\";type=image/png")));
        }
        Ok(opts.iter().map(|(k, v)| format!("{k} = {}\n", quote(v))).collect())
    }

    /// Upload a PNG under the name `file` and return its link.
    pub fn upload(&self, png: &[u8], file: &str) -> Result<String, String> {
        let image = TempFile::new(png, "png").map_err(|e| format!("temporary file: {e}"))?;
        let request = self.request(&image.0, file)?;
        let out = curl(&request)?;
        let (body, code) = out.rsplit_once('\n').unwrap_or(("", &out));
        self.link(body, code, file)
    }

    /// The uploaded image's link, from the host's reply.
    fn link(&self, body: &str, code: &str, file: &str) -> Result<String, String> {
        if !code.starts_with('2') {
            let why = self
                .expand(self.text("ErrorMessage"), file, Some(body))
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| json_path(body, "message"))
                .or_else(|| json_path(body, "error"))
                .map(|s| format!(": {}", s.chars().take(200).collect::<String>()));
            return Err(format!("HTTP {code}{}", why.unwrap_or_default()));
        }
        let template = Some(self.text("URL")).filter(|t| !t.is_empty()).unwrap_or("{response}");
        let url = self.expand(template, file, Some(body))?;
        if is_url(&url) {
            Ok(url)
        } else {
            Err("the host did not reply with a link".into())
        }
    }
}

/// Run curl with a config file; the reply is followed by a newline and the HTTP status.
pub fn curl(config: &str) -> Result<String, String> {
    // the config holds the user's token: stdin keeps it out of the process list
    let mut curl = Command::new("curl")
        .args(["-sS", "--globoff", "--connect-timeout", "15", "--max-time", "120", "-w", "\n%{http_code}", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == ErrorKind::NotFound { "curl is not installed".into() } else { format!("curl: {e}") })?;
    let sent = curl.stdin.take().map(|mut si| si.write_all(config.as_bytes()));
    let out = curl.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if let Some(Err(e)) = sent {
        return Err(format!("curl: {e}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Data on disk for another program to read, private to the user and removed on drop.
pub struct TempFile(pub PathBuf);

impl TempFile {
    pub fn new(data: &[u8], ext: &str) -> std::io::Result<TempFile> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let stamp = chrono::Local::now().timestamp_micros();
        let path = dir.join(format!("flare-{}-{stamp}.{ext}", std::process::id()));
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        let tmp = TempFile(path);
        f.write_all(data)?;
        Ok(tmp)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn is_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// Look up a simple JsonPath such as `data.link` or `files[0].url`.
pub fn json_path(json: &str, path: &str) -> Option<String> {
    let root: Value = serde_json::from_str(json).ok()?;
    let mut v = &root;
    for key in path.trim_start_matches('$').split(['.', '[', ']']).filter(|k| !k.is_empty()) {
        let key = key.trim_matches(['\'', '"']);
        v = match v {
            Value::Array(a) => a.get(key.parse::<usize>().ok()?)?,
            _ => v.get(key)?,
        };
    }
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Quote a value for a curl config file.
pub fn quote(s: &str) -> String {
    let s = s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r");
    format!("\"{s}\"")
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (0..3).fold(0, |n, i| n << 8 | *c.get(i).unwrap_or(&0) as usize);
        for i in 0..4 {
            out.push(if i <= c.len() { ABC[n >> (18 - 6 * i) & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, net::TcpListener, thread::JoinHandle};

    /// A host that answers one request with `reply` and hands back what it was sent.
    fn host(status: &'static str, reply: &'static str) -> (String, JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let (mut got, mut buf) = (vec![], [0; 4096]);
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok());
                    body.len() >= len.unwrap_or(0)
                });
                if done || n == 0 {
                    write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
                    return text;
                }
            }
        });
        (addr, served)
    }

    #[test]
    fn uploads_multipart() {
        let (addr, served) = host("200 OK", r#"{"files":[{"url":"https:\/\/i.example\/a.png"}]}"#);
        let conf = r#"{"Version":"17.0.0","RequestMethod":"POST","RequestURL":"ADDR/up","Parameters":{"a b":"1&2"},
            "Headers":{"Authorization":"to\"k$en"},"Body":"MultipartFormData","Arguments":{"title":"@{filename}"},
            "FileFormName":"img","URL":"{json:files[0].url}"}"#;
        let up = Uploader::parse(&conf.replace("ADDR", &addr)).unwrap();
        assert_eq!(up.upload(b"PNGDATA", "shot.png").unwrap(), "https://i.example/a.png");
        let got = served.join().unwrap();
        assert!(got.starts_with("POST /up?a%20b=1%262 "), "{got}");
        assert!(got.contains("Authorization: to\"k$en\r\n"), "{got}");
        assert!(got.contains("name=\"title\"\r\n\r\n@shot.png\r\n"), "{got}");
        assert!(got.contains("name=\"img\"; filename=\"shot.png\"\r\nContent-Type: image/png\r\n\r\nPNGDATA\r\n"), "{got}");
    }

    #[test]
    fn uploads_binary_and_reports_errors() {
        let (addr, served) = host("401 Unauthorized", r#"{"message":"Invalid token."}"#);
        let up = Uploader::parse(&format!(r#"{{"Version":"17.0.0","RequestMethod":"PUT","RequestURL":"{addr}","Body":"Binary"}}"#)).unwrap();
        assert_eq!(up.upload(b"PNGDATA", "shot.png").unwrap_err(), "HTTP 401: Invalid token.");
        let got = served.join().unwrap();
        assert!(got.starts_with("PUT / ") && got.contains("Content-Type: image/png\r\n") && got.ends_with("\r\n\r\nPNGDATA"), "{got}");
    }

    #[test]
    fn expands_syntax() {
        let new = Uploader::parse(r#"{"Version":"17.0.0","RequestURL":"https://h"}"#).unwrap();
        let old = Uploader::parse("\u{feff}{\"Version\":\"12.4.1\",\"RequestURL\":\"https://h\"}").unwrap();
        let reply = Some(r#"{"id":7,"d":{"u":"x"}}"#);
        assert_eq!(new.expand(r"$1\{{json:d.u}/{json:id}", "f", reply).unwrap(), "$1{x/7");
        assert_eq!(new.expand("Basic {base64:user:pass}", "f", None).unwrap(), "Basic dXNlcjpwYXNz");
        assert_eq!(old.expand("https://h/$json:d.u$", "f", reply).unwrap(), "https://h/x");
        assert!(new.expand("{json:nope}", "f", reply).is_err());
        assert!(new.expand("{regex:a}", "f", reply).is_err());
        assert_eq!(new.link("https://h/a.png\n", "200", "f").unwrap(), "https://h/a.png");
        assert!(new.link("<html>", "200", "f").is_err());
        assert!(Uploader::parse(r#"{"RequestURL":"h.example/up"}"#).is_err());
    }
}
