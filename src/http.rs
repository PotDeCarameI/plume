//! Mini serveur HTTP : sert la page du spectateur et echange les descriptions WebRTC.
use crate::net::{Join, FULL};
use crate::share::Shared;
use std::borrow::Cow;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PAGE: &[u8] = include_bytes!("viewer.html");
/// Geist, normal et moyen : la page et la fenetre partagent la meme police.
pub const FONTS: [&[u8]; 2] = [include_bytes!("../assets/fonts/Geist-Regular.ttf"), include_bytes!("../assets/fonts/Geist-Medium.ttf")];
const LOGO: &[u8] = include_bytes!("../assets/plume.svg");
/// Pour les navigateurs qui veulent une image, et l'ecran d'accueil des telephones.
const LOGO_PNG: &[u8] = include_bytes!("../assets/plume.png");
const MAX_BODY: usize = 64 * 1024;

pub fn run(l: TcpListener, sh: Arc<Shared>, joins: Sender<Join>) {
    let busy = Arc::new(AtomicU32::new(0));
    for s in l.incoming() {
        if sh.stop.load(Relaxed) {
            return;
        }
        let Ok(s) = s else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if busy.load(Relaxed) >= 16 {
            continue; // connexion fermee aussitot
        }
        busy.fetch_add(1, Relaxed);
        let (sh, joins, busy) = (sh.clone(), joins.clone(), busy.clone());
        std::thread::spawn(move || {
            let _ = handle(s, &sh, &joins);
            busy.fetch_sub(1, Relaxed);
        });
    }
}

/// Lit entete + corps, avec limites de taille et de duree.
fn read_request(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let end = Instant::now() + Duration::from_secs(5);
    let mut d = Vec::new();
    let mut b = [0u8; 4096];
    let mut want: Option<(usize, usize)> = None;
    loop {
        if want.is_none() {
            if let Some(i) = d.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&d[..i]);
                let len = header(&head, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                if len > MAX_BODY {
                    return None;
                }
                want = Some((i, len));
            } else if d.len() > 16 * 1024 {
                return None;
            }
        }
        if let Some((i, len)) = want {
            if d.len() >= i + 4 + len {
                let head = String::from_utf8_lossy(&d[..i]).into_owned();
                return Some((head, d[i + 4..i + 4 + len].to_vec()));
            }
        }
        let left = end.checked_duration_since(Instant::now())?;
        s.set_read_timeout(Some(left.max(Duration::from_millis(1)))).ok()?;
        match s.read(&mut b) {
            Ok(n) if n > 0 => d.extend_from_slice(&b[..n]),
            _ => return None,
        }
    }
}

fn is_lan(s: &TcpStream) -> bool {
    // PLUME_WAN : traite tout le monde comme venant d'Internet (tests).
    std::env::var_os("PLUME_WAN").is_none()
        && s.peer_addr().is_ok_and(|a| matches!(a.ip(), std::net::IpAddr::V4(v) if v.is_private() || v.is_loopback()))
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn handle(mut s: TcpStream, sh: &Shared, joins: &Sender<Join>) -> std::io::Result<()> {
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let Some((head, body)) = read_request(&mut s) else { return Ok(()) };
    let mut first = head.split_whitespace();
    const OK: &str = "200 OK";
    let text = |code, s: String| (code, "text/plain; charset=utf-8", Cow::Owned(s.into_bytes()));
    let (code, kind, data) = match (first.next(), first.next()) {
        (Some("GET"), Some(path)) => match asset(path) {
            Some((kind, d)) => (OK, kind, Cow::Borrowed(d)),
            None => text("404 Not Found", "Introuvable".into()),
        },
        (Some("POST"), Some("/offer")) => {
            if header(&head, "x-key") != Some(sh.key.as_str()) {
                text("403 Forbidden", "Lien invalide ou partage terminé.".into())
            } else {
                let (tx, rx) = channel();
                let _ = joins.send(Join { lan: is_lan(&s), offer: String::from_utf8_lossy(&body).into_owned(), reply: tx });
                sh.net_wake.set();
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(Ok(a)) => (OK, "application/sdp", Cow::Owned(a.into_bytes())),
                    Ok(Err(e)) if e == FULL => text("429 Too Many Requests", e),
                    Ok(Err(e)) => text("400 Bad Request", e),
                    Err(_) => text("503 Service Unavailable", "Partage indisponible.".into()),
                }
            }
        }
        _ => text("404 Not Found", "Introuvable".into()),
    };
    // La page peut changer d'un partage a l'autre ; police et logo, non.
    let cache = if kind.starts_with("font") || kind.starts_with("image") { "max-age=86400" } else { "no-store" };
    write!(
        s,
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self'; font-src 'self'; media-src blob: mediastream:; frame-ancestors 'none'\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Sound: {}\r\nConnection: close\r\n\r\n",
        data.len(),
        (sh.sound_pid.load(Relaxed) != 0) as u8
    )?;
    s.write_all(&data)
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/" => ("text/html; charset=utf-8", PAGE),
        "/plume.svg" => ("image/svg+xml", LOGO),
        "/plume.png" | "/favicon.ico" | "/apple-touch-icon.png" => ("image/png", LOGO_PNG),
        "/geist.ttf" => ("font/ttf", FONTS[0]),
        "/geist-medium.ttf" => ("font/ttf", FONTS[1]),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{asset, header};
    #[test]
    fn entetes_insensibles_a_la_casse() {
        let h = "POST /offer HTTP/1.1\r\nHost: x\r\nX-KEY:  abc ";
        assert_eq!(header(h, "x-key"), Some("abc"));
        assert_eq!(header(h, "absent"), None);
    }
    #[test]
    fn ne_sert_que_les_fichiers_connus() {
        assert_eq!(asset("/plume.png").unwrap().1[1..4], *b"PNG");
        assert!(asset("/../Cargo.toml").is_none());
    }
}
