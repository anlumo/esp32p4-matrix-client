//! The web page of the setup network: requests in, pages out. The firmware owns
//! the sockets.

/// What the page says about the join.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Connecting(String),
    Connected(String),
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Join {
    pub ssid: String,
    pub password: String,
}

/// True once the headers and the body are complete.
pub fn is_complete(request: &[u8]) -> bool {
    let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let length = String::from_utf8_lossy(&request[..end])
        .to_ascii_lowercase()
        .lines()
        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0_usize);
    request.len() - end - 4 >= length
}

/// Answer one request. Everything unknown leads to the form, so that the phones'
/// tests for such networks open it.
pub fn answer(request: &[u8], status: &Status) -> (String, Option<Join>) {
    let text = String::from_utf8_lossy(request);
    let mut line = text.lines().next().unwrap_or("").split_whitespace();
    let method = line.next().unwrap_or("");
    let path = line.next().unwrap_or("/");
    match (method, path.split('?').next().unwrap_or("/")) {
        ("GET", "/") => (page(FORM, false), None),
        ("GET", "/status") => (status_page(status), None),
        ("POST", "/connect") => {
            let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            let join = Join {
                ssid: form_value(body, "ssid"),
                password: form_value(body, "password"),
            };
            if join.ssid.is_empty() {
                (redirect("/"), None)
            } else {
                (redirect("/status"), Some(join))
            }
        }
        _ => (redirect("http://192.168.71.1/"), None),
    }
}

const FORM: &str = r#"<p>Mit welchem WLAN soll sich das Display verbinden?</p>
<form action="/connect" method="post">
<label>Name (SSID)<input name="ssid" autocomplete="off" autocapitalize="none" required></label>
<label>Passwort<input name="password" type="password" autocomplete="off"></label>
<button>Verbinden</button></form>
<p class="note">Dieses Einrichtungsnetz verschwindet, sobald das Display verbunden ist.</p>"#;

fn status_page(status: &Status) -> String {
    let (body, reload) = match status {
        Status::Waiting => ("Warte auf Name und Passwort…".into(), true),
        Status::Connecting(ssid) => (
            format!(
                "Verbinde mit <b>{}</b>… Das kann eine halbe Minute dauern. \
                 Das Ergebnis steht auch auf dem Display.",
                escape(ssid)
            ),
            true,
        ),
        Status::Connected(ip) => (
            format!(
                "Verbunden, Adresse {}. Diese Seite kann geschlossen werden.",
                escape(ip)
            ),
            false,
        ),
        Status::Failed(why) => (
            format!("{}<br><br><a href=\"/\">Erneut versuchen</a>", escape(why)),
            false,
        ),
    };
    page(&format!("<p>{body}</p>"), reload)
}

/// Looks for news every 2 s. The setup network can be away for a moment while the
/// display joins the other one; a page that reloads itself would then end in an error.
const RELOAD: &str = r#"<script>const timer=setInterval(async()=>{try{
const stop=new AbortController();setTimeout(()=>stop.abort(),4000);
const answer=await fetch("/status",{cache:"no-store",signal:stop.signal});
const news=new DOMParser().parseFromString(await answer.text(),"text/html");
document.querySelector("main").replaceWith(news.querySelector("main"));
if(!news.querySelector("script"))clearInterval(timer)}catch(e){}},2000)</script>
<noscript><meta http-equiv="refresh" content="2"></noscript>"#;

fn page(body: &str, reload: bool) -> String {
    let reload = if reload { RELOAD } else { "" };
    let html = format!(
        r#"<!DOCTYPE html><html lang="de"><head><meta charset="utf-8">{reload}
<meta name="viewport" content="width=device-width,initial-scale=1"><title>WLAN einrichten</title>
<style>body{{font-family:sans-serif;margin:0;background:#0f1318;color:#f1f4f7}}
main{{max-width:420px;margin:8vh auto;padding:1.5em;background:#171c22;border-radius:12px}}
input{{font-size:1.1em;padding:.5em;width:100%;box-sizing:border-box;margin:.3em 0 .9em}}
button{{font-size:1.1em;padding:.6em 1.6em;border:0;border-radius:8px;background:#0dbd8b;color:#fff}}
a{{color:#0dbd8b}}.note{{opacity:.6;font-size:.85em}}</style></head>
<body><main><h2>WLAN einrichten</h2>{body}</main></body></html>"#
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{html}",
        html.len()
    )
}

fn redirect(to: &str) -> String {
    format!("HTTP/1.1 303 See Other\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn form_value(body: &str, name: &str) -> String {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| url_decode(v))
        .unwrap_or_default()
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || bytes.next().and_then(|b| (b as char).to_digit(16));
                match (digit(), digit()) {
                    (Some(high), Some(low)) => (high * 16 + low) as u8,
                    _ => continue,
                }
            }
            _ => b,
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(body: &str) -> Vec<u8> {
        format!(
            "POST /connect HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn a_request_is_complete_with_its_body() {
        let request = post("ssid=a&password=b");
        assert!(is_complete(&request));
        assert!(!is_complete(&request[..request.len() - 1]));
        assert!(!is_complete(b"GET / HTTP/1.1\r\n"));
        assert!(is_complete(b"GET / HTTP/1.1\r\n\r\n"));
    }

    #[test]
    fn the_form_is_decoded() {
        let request = post("ssid=Caf%C3%A9+G%26G&password=a%2Bb%25+c%3D%3D");
        let (response, join) = answer(&request, &Status::Waiting);
        assert!(response.contains("Location: /status"));
        let join = join.unwrap();
        assert_eq!(join.ssid, "Café G&G");
        assert_eq!(join.password, "a+b% c==");
    }

    #[test]
    fn broken_escapes_do_not_panic() {
        for value in ["%", "%4", "%zz", "ä%C3", "%é1"] {
            let _ = url_decode(value);
        }
    }

    #[test]
    fn no_name_no_join() {
        assert_eq!(answer(&post("ssid=&password=x"), &Status::Waiting).1, None);
    }

    #[test]
    fn phone_probes_lead_to_the_form() {
        let (response, _) = answer(b"GET /generate_204 HTTP/1.1\r\n\r\n", &Status::Waiting);
        assert!(response.contains("Location: http://192.168.71.1/"));
    }

    #[test]
    fn only_an_open_result_is_asked_for_again() {
        let page = |status| answer(b"GET /status HTTP/1.1\r\n\r\n", &status).0;
        for status in [Status::Waiting, Status::Connecting("a".into())] {
            assert!(page(status).contains("<script>"));
        }
        let failed = page(Status::Failed("Nein".into()));
        assert!(!failed.contains("<script>") && failed.contains("Erneut versuchen"));
        assert!(!page(Status::Connected("1.2.3.4".into())).contains("<script>"));
    }

    #[test]
    fn network_names_are_escaped() {
        let status = Status::Connecting("<script>".into());
        let (response, _) = answer(b"GET /status HTTP/1.1\r\n\r\n", &status);
        assert!(response.contains("<b>&lt;script&gt;</b>"));
    }
}
