//! The web page of the setup network: requests in, pages out. The firmware owns
//! the sockets.

use crate::wifi::Network;

/// What the page says about the join.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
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

/// What the pages are made of.
#[derive(Debug, Clone, Default)]
pub struct Content {
    pub status: Status,
    /// From the last search, the strongest first.
    pub networks: Vec<Network>,
    /// What was picked before, to try it again with another password.
    pub last: String,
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
pub fn answer(request: &[u8], content: &Content) -> (String, Option<Join>) {
    let text = String::from_utf8_lossy(request);
    let mut line = text.lines().next().unwrap_or("").split_whitespace();
    let method = line.next().unwrap_or("");
    let path = line.next().unwrap_or("/");
    match (method, path.split('?').next().unwrap_or("/")) {
        ("GET", "/") => (page(&form(content), false), None),
        ("GET", "/status") => (status_page(&content.status), None),
        ("POST", "/connect") => {
            let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            let mut join = Join {
                ssid: form_value(body, "ssid"),
                password: form_value(body, "password"),
            };
            if join.ssid.is_empty() {
                join.ssid = form_value(body, "other");
            }
            if join.ssid.is_empty() {
                (redirect("/"), None)
            } else {
                (redirect("/status"), Some(join))
            }
        }
        _ => (redirect("http://192.168.71.1/"), None),
    }
}

/// The networks as a list, and a field for one that is not in it, because it is hidden
/// or came later. The script only saves a touch: without it the field has to be picked.
fn form(content: &Content) -> String {
    let last = &content.last;
    let checked = |is: bool| if is { " checked" } else { "" };
    let mut list = String::new();
    for network in &content.networks {
        let name = escape(&network.ssid);
        let is_last = checked(network.ssid == *last);
        let open = if network.secure {
            ""
        } else {
            "<small>offen</small>"
        };
        list += &format!(
            r#"<label><input type="radio" name="ssid" value="{name}" required{is_last}>
<span>{name}</span>{open}</label>
"#
        );
    }
    let is_other = !last.is_empty() && !content.networks.iter().any(|n| n.ssid == *last);
    let other = if is_other {
        escape(last)
    } else {
        String::new()
    };
    let is_other = checked(is_other || content.networks.is_empty());
    format!(
        r#"<p>Mit welchem WLAN soll sich das Display verbinden?</p>
<form action="/connect" method="post"><div class="list">
{list}<label><input type="radio" name="ssid" value="" id="other" required{is_other}>
<input name="other" value="{other}" placeholder="Anderes Netzwerk" aria-label="Anderes Netzwerk"
 autocomplete="off" autocapitalize="none" onfocus="document.getElementById('other').checked=true"></label></div>
<label>Passwort<input name="password" type="password" autocomplete="off"></label>
<button>Verbinden</button></form>
<p class="note">Das Display kann nur WLANs mit 2,4 GHz. Dieses Einrichtungsnetz verschwindet,
sobald es verbunden ist.</p>"#
    )
}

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
main{{max-width:420px;margin:4vh auto;padding:1.5em;background:#171c22;border-radius:12px}}
input{{font-size:1.1em;padding:.5em;width:100%;box-sizing:border-box;margin:.3em 0 .9em}}
.list{{margin:0 0 1.2em;border:1px solid #39424c;border-radius:8px;max-height:46vh;overflow:auto}}
.list label{{display:flex;align-items:center;gap:.8em;padding:.7em .9em}}
.list label+label{{border-top:1px solid #2a323a}}
.list span{{flex:1;min-width:0;overflow-wrap:anywhere}}.list input{{margin:0}}
input[type=radio]{{width:1.3em;height:1.3em;flex:none;accent-color:#0dbd8b}}
button{{font-size:1.1em;padding:.6em 1.6em;border:0;border-radius:8px;background:#0dbd8b;color:#fff}}
a{{color:#0dbd8b}}small,.note{{opacity:.6}}.note{{font-size:.85em}}</style></head>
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

    /// Two networks were found, and `last` was tried before.
    fn found(last: &str) -> Content {
        let network = |ssid: &str, secure| Network {
            ssid: ssid.into(),
            rssi: -50,
            secure,
        };
        Content {
            networks: vec![network("Zuhause", true), network("Café \"<b>\"", false)],
            last: last.into(),
            ..Content::default()
        }
    }

    fn form_page(content: &Content) -> String {
        answer(b"GET / HTTP/1.1\r\n\r\n", content).0
    }

    fn page_of(status: Status) -> String {
        let content = Content {
            status,
            ..Content::default()
        };
        answer(b"GET /status HTTP/1.1\r\n\r\n", &content).0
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
        let (response, join) = answer(&request, &Content::default());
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
        for body in ["ssid=&password=x", "ssid=&other=&password=x", ""] {
            assert_eq!(answer(&post(body), &found("")).1, None);
        }
    }

    #[test]
    fn the_list_goes_before_the_field() {
        let join = |body| answer(&post(body), &found("")).1.unwrap().ssid;
        assert_eq!(join("ssid=Zuhause&other=x&password=y"), "Zuhause");
        assert_eq!(join("ssid=&other=versteckt&password=y"), "versteckt");
    }

    #[test]
    fn the_form_shows_the_networks() {
        let page = form_page(&found(""));
        assert!(page.contains("value=\"Zuhause\" required>\n<span>Zuhause</span></label>"));
        let name = "Café &quot;&lt;b&gt;&quot;";
        let open = format!("value=\"{name}\" required>\n<span>{name}</span><small>offen</small>");
        assert!(page.contains(&open));
        // Nothing is picked for the user, and there is a field for others.
        assert!(!page.contains(" checked>") && page.contains("name=\"other\" value=\"\""));
    }

    #[test]
    fn the_last_choice_is_there_again() {
        let page = form_page(&found("Zuhause"));
        assert!(page.contains("value=\"Zuhause\" required checked>"));
        assert_eq!(page.matches(" checked>").count(), 1);
        let page = form_page(&found("versteckt"));
        assert!(page.contains("id=\"other\" required checked>"));
        assert!(page.contains("name=\"other\" value=\"versteckt\""));
        assert_eq!(page.matches(" checked>").count(), 1);
        // Without a list only the field is left.
        assert!(form_page(&Content::default()).contains("id=\"other\" required checked>"));
    }

    #[test]
    fn phone_probes_lead_to_the_form() {
        let (response, _) = answer(b"GET /generate_204 HTTP/1.1\r\n\r\n", &Content::default());
        assert!(response.contains("Location: http://192.168.71.1/"));
    }

    #[test]
    fn only_an_open_result_is_asked_for_again() {
        for status in [Status::Waiting, Status::Connecting("a".into())] {
            assert!(page_of(status).contains("<script>"));
        }
        let failed = page_of(Status::Failed("Nein".into()));
        assert!(!failed.contains("<script>") && failed.contains("Erneut versuchen"));
        assert!(!page_of(Status::Connected("1.2.3.4".into())).contains("<script>"));
    }

    #[test]
    fn network_names_are_escaped() {
        let response = page_of(Status::Connecting("<script>".into()));
        assert!(response.contains("<b>&lt;script&gt;</b>"));
    }
}
