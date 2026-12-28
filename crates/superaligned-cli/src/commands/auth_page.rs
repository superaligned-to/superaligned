use url::Url;

const STYLE: &str = ":root{color-scheme:light dark;--ground:#fff;--ink:#0d0d0d;--sec:#5d5d5d;--ok:#126e44;--err:#c03838}@media(prefers-color-scheme:dark){:root{--ground:#000;--ink:#ececec;--sec:#b4b4b4;--ok:#52c98e;--err:#f07a7a}}*{box-sizing:border-box}body{position:relative;isolation:isolate;display:grid;grid-template:1fr auto 1fr/minmax(0,640px);justify-content:center;gap:32px;min-block-size:100dvh;margin:0;padding:24px 20px;background:var(--ground);color:var(--ink);font:400 .9375rem/1.5 \"Public Sans\",system-ui,sans-serif;text-align:center;-webkit-font-smoothing:antialiased}header{display:flex;align-items:center;justify-content:center;gap:8px;align-self:start}header svg{inline-size:30px;block-size:15px;transform:translateY(1px)}b{font:800 1.1875rem/1 Manrope,system-ui,sans-serif;letter-spacing:-.05em}main{padding-block-end:clamp(0px,12dvh,120px)}h1{display:inline-flex;align-items:center;gap:6px;margin:0 0 14px;color:var(--tone);font-size:.9375rem;font-weight:600}h1 svg{inline-size:16px;block-size:16px}p{margin:0;color:var(--sec);text-wrap:balance}.line{margin:0 0 14px;color:var(--ink);font-size:clamp(2.125rem,5vw,3.5rem);font-weight:600;line-height:1.04;letter-spacing:-.04em;white-space:pre-line}.pixels{position:absolute;inset:0;z-index:-1;overflow:clip;container-type:size}.pixels svg{position:absolute;inset-block-end:0;inset-inline-start:50%;translate:-50%;inline-size:calc(44*round(clamp(40px,min(6cqw,9cqh),140px),1px));block-size:calc(12*round(clamp(40px,min(6cqw,9cqh),140px),1px))}";

const BRAND: &str = "<header><svg viewBox=\"15.50 32.46 71.70 35.20\" fill=\"none\" stroke=\"currentColor\" aria-hidden=\"true\"><path d=\"M21.60 61.56 C24.20 53.17 27.80 38.56 37.10 38.56 C48.12 38.56 45.08 58.06 56.10 58.06 C64.35 58.06 63.30 51.06 71.10 51.06 L81.10 51.06\" stroke-width=\"10.2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></svg><b>superaligned</b></header>";

#[derive(Clone, Copy)]
pub enum Outcome {
    SignedIn,
    Cancelled,
    Failed(&'static str),
}

struct Parts {
    status: &'static str,
    tone: &'static str,
    pixels: &'static str,
    icon: &'static str,
    heading: &'static str,
    line: &'static str,
    body: &'static str,
}

impl Outcome {
    const fn parts(self) -> Parts {
        match self {
            Self::SignedIn => Parts {
                status: "200 OK",
                tone: "ok",
                pixels: include_str!("pixels/ok.svg"),
                icon: "M5 14L8.5 17.5L19 6.5",
                heading: "Signed in",
                line: "Say it once.\nYour agents remember.",
                body: "Return to your terminal. You can close this tab.",
            },
            Self::Cancelled => Parts {
                status: "200 OK",
                tone: "sec",
                pixels: include_str!("pixels/neutral.svg"),
                icon: "M18.9991 19L5 5.00098M19 5L5.00092 18.999",
                heading: "Sign-in canceled",
                line: "Forget we asked.",
                body: "Nothing has changed. You can close this tab.",
            },
            Self::Failed(reason) => Parts {
                status: "400 Bad Request",
                tone: "err",
                pixels: include_str!("pixels/err.svg"),
                icon: "M13.9248 21H10.0752C5.44476 21 3.12955 21 2.27636 19.4939C1.42317 17.9879 2.60736 15.9914 4.97574 11.9985L6.90057 8.75333C9.17559 4.91778 10.3131 3 12 3C13.6869 3 14.8244 4.91777 17.0994 8.75332L19.0243 11.9985C21.3926 15.9914 22.5768 17.9879 21.7236 19.4939C20.8704 21 18.5552 21 13.9248 21ZM12 9V13M12 17V17.01",
                heading: "Sign-in failed",
                line: "That did not stick.",
                body: reason,
            },
        }
    }
}

pub fn response(outcome: Outcome, base_url: &str) -> String {
    let Parts {
        status,
        tone,
        pixels,
        icon,
        heading,
        line,
        body,
    } = outcome.parts();
    let origin = Url::parse(base_url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let doc = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{heading} | Superaligned</title><style>@font-face{{font-family:\"Public Sans\";font-weight:400 700;src:url({origin}/assets/fonts/public-sans.woff2) format(\"woff2\")}}@font-face{{font-family:Manrope;font-weight:800;src:url({origin}/assets/fonts/manrope-extrabold.woff2) format(\"woff2\")}}{STYLE}</style></head><body>{BRAND}<div class=\"pixels\">{pixels}</div><main><h1 style=\"--tone:var(--{tone})\"><svg viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"{icon}\"/></svg>{heading}</h1><p class=\"line\">{line}</p><p>{body}</p></main></body></html>"
    );
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-security-policy: default-src 'none'; style-src 'unsafe-inline'; font-src {origin}\r\ncache-control: no-store\r\nreferrer-policy: no-referrer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{doc}",
        doc.len()
    )
}

#[cfg(test)]
mod tests {
    use super::{Outcome, response};

    #[test]
    fn loads_fonts_only_from_the_server_that_signs_in() {
        let page = response(
            Outcome::SignedIn,
            "https://cloud.example.test:8443/base?x=<y>",
        );
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(page.contains("font-src https://cloud.example.test:8443\r\n"));
        assert!(
            page.contains("url(https://cloud.example.test:8443/assets/fonts/public-sans.woff2)")
        );
        assert!(!page.contains("<y>"));
    }

    #[test]
    fn length_matches_the_body_and_a_failure_is_a_bad_request() {
        let page = response(Outcome::Failed("Missing authorization code."), "not a url");
        let (head, body) = page.split_once("\r\n\r\n").unwrap_or_default();
        assert!(head.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(head.contains(&format!("content-length: {}", body.len())));
    }
}
