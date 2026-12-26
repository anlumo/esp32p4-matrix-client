//! QR codes with the login of a WiFi, as phones show them to share their network:
//! `WIFI:T:WPA;S:name;P:password;;`.

#[derive(Debug, PartialEq, Eq)]
pub enum Code {
    Login {
        ssid: String,
        /// Empty for an open network.
        password: String,
    },
    /// A network where everybody has a name and a password of their own.
    Enterprise,
    /// Something else, for example a web address.
    Other,
}

pub fn parse(text: &str) -> Code {
    let text = text.trim();
    let Some(fields) = text.get(..5).filter(|p| p.eq_ignore_ascii_case("WIFI:")) else {
        return Code::Other;
    };
    let fields = split(&text[fields.len()..]);
    let field = |key: &str| {
        let mut found = fields.iter();
        found.find_map(|(k, v)| k.eq_ignore_ascii_case(key).then(|| v.clone()))
    };
    let ssid = field("S").unwrap_or_default();
    let kind = field("T").unwrap_or_default().to_ascii_uppercase();
    if ssid.is_empty() {
        Code::Other
    } else if kind.contains("EAP") || field("E").is_some() {
        Code::Enterprise
    } else {
        let open = kind == "NOPASS";
        let password = field("P").filter(|_| !open).unwrap_or_default();
        Code::Login { ssid, password }
    }
}

/// `key:value;key:value;`, where a backslash takes the meaning from the next letter.
fn split(text: &str) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    let (mut key, mut value) = (None, String::new());
    // A name that looks like a number can be in quotes, which are not part of it.
    let mut quotes = (false, false);
    let mut letters = text.chars();
    while let Some(letter) = letters.next() {
        match letter {
            ';' => {
                if quotes == (true, true) && value.len() > 1 {
                    value = value[1..value.len() - 1].into();
                }
                if let Some(key) = key.take() {
                    fields.push((key, core::mem::take(&mut value)));
                }
                value.clear();
                quotes = (false, false);
            }
            ':' if key.is_none() => key = Some(core::mem::take(&mut value)),
            '\\' => {
                value.extend(letters.next());
                quotes.1 = false;
            }
            _ => {
                quotes.0 |= letter == '"' && value.is_empty();
                quotes.1 = letter == '"';
                value.push(letter);
            }
        }
    }
    // Some leave out the end.
    if let Some(key) = key {
        fields.push((key, value));
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(ssid: &str, password: &str) -> Code {
        Code::Login {
            ssid: ssid.into(),
            password: password.into(),
        }
    }

    #[test]
    fn logins_of_phones_are_understood() {
        let code = parse("WIFI:T:WPA;S:Zuhause;P:geheim123;;");
        assert_eq!(code, login("Zuhause", "geheim123"));
        // Android 12, iOS 18, any order
        let code = parse("WIFI:S:Café Gäste;T:SAE;P:a b;H:false;;");
        assert_eq!(code, login("Café Gäste", "a b"));
        assert_eq!(parse("wifi:p:x;s:y;t:wpa;;"), login("y", "x"));
        assert_eq!(parse("WIFI:T:nopass;S:offen;P:;;"), login("offen", ""));
        assert_eq!(parse("WIFI:S:offen;;"), login("offen", ""));
        assert_eq!(parse("WIFI:S:kurz;P:ohne Ende"), login("kurz", "ohne Ende"));
    }

    #[test]
    fn special_letters_belong_to_the_name() {
        let code = parse(r#"WIFI:T:WPA;S:a\;b\:c\\d\,e;P:x:y\;z\";;"#);
        assert_eq!(code, login(r"a;b:c\d,e", "x:y;z\""));
        // In quotes, because it could be a number.
        assert_eq!(
            parse(r#"WIFI:S:"1234";P:"12345678";;"#),
            login("1234", "12345678")
        );
        // These quotes are part of the name.
        assert_eq!(parse(r#"WIFI:S:\"ab\";;"#), login("\"ab\"", ""));
        assert_eq!(parse(r#"WIFI:S:";P:";;"#), login("\"", "\""));
    }

    #[test]
    fn everything_else_is_refused() {
        for text in [
            "",
            "WIFI:",
            "WIFI:;;;",
            "WIFI:T:WPA;P:x;;",
            "https://example.org/WIFI:S:x;;",
            "ä€WIFI",
            r"WIFI:\",
        ] {
            assert_eq!(parse(text), Code::Other, "{text}");
        }
        let company = "WIFI:T:WPA2-EAP;S:Firma;E:PEAP;I:anna;P:x;;";
        assert_eq!(parse(company), Code::Enterprise);
    }
}
