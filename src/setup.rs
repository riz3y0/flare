//! Connecting an image host: a page served to the user's own browser, where they can log in
//! to the host, paste keys and use their password manager. The result is saved as a .sxcu file.

use crate::upload::{config_path, curl, json_path, quote, Uploader};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        mpsc::{channel, Sender},
        Arc,
    },
    time::{Duration, Instant},
};

const PAGE: &str = include_str!("setup.html");
const PATIENCE: Duration = Duration::from_secs(15 * 60);
const MAX_REQUEST: usize = 1 << 20;

type Outcome = Result<Uploader, String>;

enum Fail {
    /// the account has two-factor login and needs a code
    NeedCode,
    Msg(String),
}

impl From<String> for Fail {
    fn from(s: String) -> Fail {
        Fail::Msg(s)
    }
}

impl From<&str> for Fail {
    fn from(s: &str) -> Fail {
        Fail::Msg(s.into())
    }
}

struct Session {
    /// unguessable path prefix, so no other page or program can talk to us
    secret: String,
    /// a screenshot is waiting to be uploaded
    pending: bool,
    config: PathBuf,
}

/// Open the setup page and wait until the user has connected a host.
pub fn run(pending: bool) -> Outcome {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("setup page: {e}"))?;
    let addr = listener.local_addr().map_err(|e| format!("setup page: {e}"))?;
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| format!("setup page: {e}"))?;
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("http://{addr}/{secret}/");
    eprintln!("Connect an image host in your browser: {url}");
    let opened = Command::new("xdg-open").arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Err(e) = opened {
        // from a terminal the printed address still works; from a key binding nobody sees it
        if pending {
            return Err(format!("could not open a browser ({e}); run \"flare setup\" in a terminal"));
        }
    }
    serve(listener, Session { secret, pending, config: config_path() }, PATIENCE)
}

fn serve(listener: TcpListener, session: Session, patience: Duration) -> Outcome {
    listener.set_nonblocking(true).map_err(|e| format!("setup page: {e}"))?;
    let session = Arc::new(session);
    let (tx, rx) = channel();
    let start = Instant::now();
    while start.elapsed() < patience {
        if let Ok(done) = rx.try_recv() {
            return done;
        }
        match listener.accept() {
            // browsers open spare connections they never use, so none may block the others
            Ok((stream, _)) => {
                let (session, tx) = (session.clone(), tx.clone());
                std::thread::spawn(move || session.answer(stream, &tx));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => return Err(format!("setup page: {e}")),
        }
    }
    Err("setup was not finished".into())
}

impl Session {
    fn answer(&self, mut stream: TcpStream, done: &Sender<Outcome>) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some((line, body)) = read_request(&mut stream) else { return };
        let mut words = line.split(' ');
        let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let action = path.strip_prefix('/').and_then(|p| p.strip_prefix(self.secret.as_str()));
        match (method, action) {
            ("GET", Some("/")) => reply(&mut stream, "200 OK", "text/html; charset=utf-8", &self.page()),
            ("POST", Some("/connect")) => {
                let form = serde_json::from_str(&body).unwrap_or(Value::Null);
                let result = connect(&form).and_then(|conf| Ok(save(&self.config, &conf)?));
                let answer = match &result {
                    Ok(_) => json!({"ok": true}),
                    Err(Fail::NeedCode) => json!({"needCode": true}),
                    Err(Fail::Msg(e)) => json!({"error": e}),
                };
                reply(&mut stream, "200 OK", "application/json", &answer.to_string());
                if let Ok(host) = result {
                    let _ = done.send(Ok(host));
                }
            }
            ("POST", Some("/cancel")) => {
                reply(&mut stream, "200 OK", "application/json", "{}");
                let _ = done.send(Err("setup was cancelled".into()));
            }
            _ => reply(&mut stream, "404 Not Found", "text/plain", "Not found"),
        }
    }

    fn page(&self) -> String {
        let current = Uploader::load_from(&self.config).ok().map(|u| u.name());
        let state = json!({"pending": self.pending, "current": current});
        // "<" could end the script element
        PAGE.replace("/*STATE*/null", &state.to_string().replace('<', "\\u003c"))
    }
}

/// The request line and body.
fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let (mut got, mut buf) = (vec![], [0; 4096]);
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).into_owned();
            let len = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map_or(Some(0), |(_, v)| v.trim().parse::<usize>().ok())?;
            if len > MAX_REQUEST {
                return None;
            }
            if let Some(body) = got.get(end + 4..end + 4 + len) {
                return Some((head.lines().next()?.into(), String::from_utf8_lossy(body).into_owned()));
            }
        }
        let n = stream.read(&mut buf).ok()?;
        if n == 0 || got.len() > MAX_REQUEST + 65536 {
            return None;
        }
        got.extend_from_slice(&buf[..n]);
    }
}

fn reply(stream: &mut TcpStream, status: &str, mime: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; \
         style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; \
         frame-ancestors 'none'\r\n\r\n{body}",
        body.len()
    );
}

/// Check what the user entered with the host and turn it into a ShareX uploader.
fn connect(form: &Value) -> Result<Value, Fail> {
    let field = |k: &str| form[k].as_str().unwrap_or("").trim();
    match field("host") {
        "nest" => {
            let key = secret(field("key"), "Paste your API key")?;
            let (code, body) = get("https://nest.rip/api/files/info", key)?;
            check("nest.rip", &code, &body, "nest.rip doesn't accept this key. Copy it again and paste the whole key")?;
            Ok(uploader("nest.rip", "https://nest.rip/api/files/upload", "files", "{json:fileURL}", key))
        }
        "catbox" => {
            let mut args = json!({"reqtype": "fileupload"});
            if !field("userhash").is_empty() {
                args["userhash"] = escape(secret(field("userhash"), "")?).into();
            }
            Ok(json!({
                "Version": "17.0.0", "Name": "Catbox", "RequestMethod": "POST",
                "RequestURL": "https://catbox.moe/user/api.php", "Body": "MultipartFormData",
                "Arguments": args, "FileFormName": "fileToUpload", "URL": "{response}",
            }))
        }
        "zipline" => {
            let server = server_url(field("server"))?;
            let token = if field("token").is_empty() {
                // passwords may begin or end with spaces
                zipline_login(&server, field("username"), form["password"].as_str().unwrap_or(""), field("code"))?
            } else {
                let token = secret(field("token"), "")?;
                let (code, body) = get(&format!("{server}/api/user/token"), token)?;
                check(&server, &code, &body, "The server doesn't accept this token")?;
                token.to_string()
            };
            Ok(uploader("Zipline", &format!("{}/api/upload", escape(&server)), "file", "{json:files[0].url}", &token))
        }
        "file" => {
            let text = form["file"].as_str().unwrap_or("");
            if text.is_empty() {
                return Err("Choose a .sxcu file".into());
            }
            Uploader::parse(text)?;
            Ok(serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?)
        }
        _ => Err("Choose a host".into()),
    }
}

fn uploader(name: &str, url: &str, field: &str, link: &str, key: &str) -> Value {
    json!({
        "Version": "17.0.0", "Name": name, "RequestMethod": "POST", "RequestURL": url,
        "Headers": {"Authorization": escape(key)}, "Body": "MultipartFormData", "FileFormName": field, "URL": link,
    })
}

/// Keep ShareX syntax characters in a value literal.
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('{', "\\{")
}

fn secret<'a>(s: &'a str, missing: &str) -> Result<&'a str, Fail> {
    if s.is_empty() {
        return Err(missing.into());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("That doesn't look like a key: it contains spaces".into());
    }
    Ok(s)
}

fn server_url(s: &str) -> Result<String, Fail> {
    let s = s.trim_end_matches('/');
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return Err("Enter your server's address, such as https://zipline.example.com".into());
    }
    Ok(if s.starts_with("https://") || s.starts_with("http://") { s.into() } else { format!("https://{s}") })
}

fn get(url: &str, key: &str) -> Result<(String, String), String> {
    let header = quote(&format!("Authorization: {key}"));
    let out = curl(&format!("url = {}\nheader = {header}\n", quote(url)))?;
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", &out));
    Ok((code.into(), body.into()))
}

/// `rejected` is what to tell the user when the host turned their key down.
fn check(host: &str, code: &str, body: &str, rejected: &str) -> Result<(), Fail> {
    match code {
        "401" => Err(rejected.into()),
        c if c.starts_with('2') && serde_json::from_str::<Value>(body).is_ok() => Ok(()),
        c if c.starts_with('2') => Err(format!("{host} gave an unexpected reply. Is the address right?").into()),
        c => Err(format!("{host} answered with HTTP {c}{}", reason(body)).into()),
    }
}

fn reason(body: &str) -> String {
    json_path(body, "message")
        .or_else(|| json_path(body, "error"))
        .map(|s| format!(": {}", s.chars().take(200).collect::<String>()))
        .unwrap_or_default()
}

/// Log in to Zipline and fetch the account's upload token. The password is not kept.
fn zipline_login(server: &str, username: &str, password: &str, code: &str) -> Result<String, Fail> {
    if username.is_empty() || password.is_empty() {
        return Err("Enter your username and password".into());
    }
    let mut login = json!({"username": username, "password": password});
    if !code.is_empty() {
        login["code"] = code.into();
    }
    // one curl for both requests keeps the session cookie in its memory; cookie = "" turns cookies on
    let out = curl(&format!(
        "url = {}\ncookie = \"\"\nheader = \"Content-Type: application/json\"\ndata-raw = {}\nnext\nsilent\nshow-error\ngloboff\n\
         connect-timeout = 15\nmax-time = 120\nwrite-out = \"\\n%{{http_code}}\"\nurl = {}\ncookie = \"\"\n",
        quote(&format!("{server}/api/auth/login")),
        quote(&login.to_string()),
        quote(&format!("{server}/api/user/token")),
    ))?;
    // two replies, each a body, a newline and its status, with nothing in between
    let (rest, token_code) = out.rsplit_once('\n').unwrap_or(("", &out));
    let (login_body, rest) = rest.rsplit_once('\n').unwrap_or((rest, ""));
    let (login_code, token_body) = rest.split_at_checked(3).unwrap_or((rest, ""));
    if !login_code.starts_with('2') {
        return Err(match login_code {
            "400" | "401" | "403" => format!("Login failed{}", reason(login_body)),
            c => format!("{server} answered with HTTP {c}{}", reason(login_body)),
        }
        .into());
    }
    let answer: Value = serde_json::from_str(login_body).map_err(|_| format!("{server} doesn't look like a Zipline server"))?;
    if answer["totp"] == true {
        return Err(Fail::NeedCode);
    }
    json_path(token_body, "token").filter(|t| !t.is_empty() && token_code.starts_with('2')).ok_or_else(|| {
        Fail::Msg("Logged in, but the server gave no upload token. Use \"Copy token\" in Zipline's avatar menu and paste it instead".into())
    })
}

/// Write the uploader for the user's eyes only, replacing the old one in a single step.
fn save(path: &Path, conf: &Value) -> Outcome {
    let text = format!("{conf:#}\n");
    let host = Uploader::parse(&text)?;
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(text.as_bytes())?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A Zipline server with two-factor login, for as long as the test runs.
    fn zipline() -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut head = vec![];
                // the cookie is what the test is about, so look at the raw request
                let mut buf = [0; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") || (head.starts_with(b"POST") && !head.ends_with(b"}")) {
                    let n = s.read(&mut buf).unwrap();
                    head.extend_from_slice(&buf[..n]);
                }
                let req = String::from_utf8(head).unwrap();
                let (status, cookie, body) = if req.starts_with("POST /api/auth/login") {
                    if !req.contains(r#""password":" p\"w ""#) {
                        ("401 Unauthorized", "", r#"{"error":"Invalid username or password"}"#)
                    } else if !req.contains(r#""code":"123456""#) {
                        ("200 OK", "", r#"{"totp":true}"#)
                    } else {
                        ("200 OK", "Set-Cookie: zipline_session=s3; Path=/\r\n", r#"{"user":{"id":"1"}}"#)
                    }
                } else if req.contains("zipline_session=s3") || req.contains("Authorization: tok{1}\r\n") {
                    ("200 OK", "", r#"{"token":"tok{1}"}"#)
                } else {
                    ("401 Unauthorized", "", r#"{"error":"not logged in"}"#)
                };
                write!(s, "HTTP/1.1 {status}\r\n{cookie}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        format!("http://{addr}")
    }

    fn message(r: Result<Value, Fail>) -> String {
        match r {
            Err(Fail::Msg(m)) => m,
            Err(Fail::NeedCode) => "need code".into(),
            Ok(v) => panic!("accepted: {v}"),
        }
    }

    #[test]
    fn zipline_logs_in() {
        let server = zipline();
        let form = |pw: &str, code: &str| json!({"host": "zipline", "server": format!("{server}/"), "username": "me", "password": pw, "code": code});
        assert_eq!(message(connect(&form("bad", ""))), "Login failed: Invalid username or password");
        assert_eq!(message(connect(&form(" p\"w ", ""))), "need code");
        let conf = connect(&form(" p\"w ", "123456")).ok().unwrap();
        assert_eq!(conf["RequestURL"], format!("{server}/api/upload"));
        assert_eq!(conf["Headers"]["Authorization"], r"tok\{1}");
        assert!(!conf.to_string().contains("p\\\"w"), "the password must not be kept");
        assert!(connect(&json!({"host": "zipline", "server": server, "token": "tok{1}"})).is_ok());
        assert_eq!(message(connect(&json!({"host": "zipline", "server": server, "token": "x"}))), "The server doesn't accept this token");
    }

    #[test]
    fn page_connects_a_host() {
        let dir = std::env::temp_dir().join(format!("flare-setup-{}", std::process::id()));
        let config = dir.join("flare/uploader.sxcu");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let session = Session { secret: "s3cret".into(), pending: true, config: config.clone() };
        let served = std::thread::spawn(move || serve(l, session, Duration::from_secs(20)));
        let ask = |req: &str, body: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            write!(s, "{req} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let _idle = TcpStream::connect(addr).unwrap();
        assert!(ask("GET /", "").starts_with("HTTP/1.1 404"));
        assert!(ask("POST /wrong/connect", r#"{"host":"catbox"}"#).starts_with("HTTP/1.1 404"));
        assert!(ask("GET /s3cret/", "").contains(r#""pending":true"#));
        assert!(ask("POST /s3cret/connect", r#"{"host":"nest","key":""}"#).ends_with(r#"{"error":"Paste your API key"}"#));
        assert!(ask("POST /s3cret/connect", r#"{"host":"file","file":"{}"}"#).contains("RequestURL"));
        assert!(!config.exists());
        assert!(ask("POST /s3cret/connect", r#"{"host":"catbox"}"#).ends_with(r#"{"ok":true}"#));
        assert_eq!(served.join().unwrap().unwrap().name(), "Catbox");
        assert_eq!(std::fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Uploader::load_from(&config).unwrap().name(), "Catbox");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
