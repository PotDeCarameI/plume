//! WebRTC : un seul socket UDP et un seul thread pour tous les spectateurs.
use crate::share::Shared;
use crate::sync::{wait_any, Event, Timer};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::format::Codec;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as Ev, IceConnectionState, Input, Output, Rtc, RtcConfig};
use windows::Win32::Networking::WinSock::{WSAEventSelect, FD_READ, SOCKET, WSAEVENT};

pub const MAX_VIEWERS: usize = 10;
/// Refus : deja MAX_VIEWERS spectateurs.
pub const FULL: &str = "complet";
const START_KBPS: u32 = 2500;

/// Image H.264 encodee, partagee sans copie entre les spectateurs.
pub struct Frame {
    pub at: Instant,
    pub t90: u64,
    pub data: Arc<[u8]>,
}

/// Paquet Opus de 20 ms.
pub struct Sound {
    pub at: Instant,
    pub t48: u64,
    pub data: Arc<[u8]>,
}

pub enum Media {
    Image(Frame),
    Sound(Sound),
}

/// Demande d'un navigateur : son offre SDP, et ou renvoyer la reponse.
pub struct Join {
    pub offer: String,
    /// Reseau local : debit garanti, inutile de l'estimer (l'estimateur confondrait
    /// un PC charge avec un reseau sature).
    pub lan: bool,
    pub reply: Sender<Result<String, String>>,
}

struct Peer {
    rtc: Rtc,
    video: Option<(Mid, Pt)>,
    audio: Option<(Mid, Pt)>,
    connected: bool,
    started: bool,
    born: Instant,
    kbps: u32,
    lan: bool,
    next: Instant,
}

/// Adresse locale qui sert a joindre `to` (aucun paquet n'est envoye).
pub fn local_ip_for(to: SocketAddr) -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(to).ok()?;
    Some(s.local_addr().ok()?.ip())
}

/// Toutes les adresses IPv4 de la machine, la principale en premier.
pub fn local_ips() -> Vec<IpAddr> {
    use std::net::ToSocketAddrs;
    let mut v: Vec<IpAddr> = local_ip_for(([8, 8, 8, 8], 53).into()).into_iter().collect();
    if let Ok(all) = ("..localmachine", 0).to_socket_addrs() {
        for a in all {
            let ip = a.ip();
            if matches!(ip, IpAddr::V4(x) if !x.is_loopback() && !x.is_link_local()) && !v.contains(&ip) {
                v.push(ip);
            }
        }
    }
    v
}

fn join(offer: &str, port: u16, public: Option<SocketAddr>, lan: bool, max_kbps: u32) -> Result<(Rtc, String), String> {
    let offer = SdpOffer::from_sdp_string(offer).map_err(|e| format!("Offre invalide : {e}"))?;
    let mut rtc = RtcConfig::new()
        .clear_codecs()
        .enable_h264(true)
        .enable_opus(true, false)
        .set_ice_lite(true)
        .enable_bwe((!lan).then(|| Bitrate::kbps(START_KBPS.min(max_kbps) as u64)))
        .build(Instant::now());
    let ips = local_ips();
    for ip in &ips {
        if let Ok(c) = Candidate::host(SocketAddr::new(*ip, port), "udp") {
            rtc.add_local_candidate(c);
        }
    }
    if let Some(p) = public {
        // Annoncee comme "host" : en mode ice-lite, str0m rejette sans rien dire les candidats
        // "srflx", et un spectateur distant ne recevrait que des adresses locales.
        if let Ok(c) = Candidate::host(p, "udp") {
            rtc.add_local_candidate(c);
        }
    }
    let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| format!("Offre refusée : {e}"))?;
    rtc.bwe().set_bitrate(Bitrate::kbps(0), Bitrate::kbps(max_kbps as u64));
    Ok((rtc, answer.to_sdp_string()))
}

impl Peer {
    fn on_event(&mut self, e: Ev, sh: &Shared) {
        match e {
            Ev::IceConnectionStateChange(IceConnectionState::Disconnected) => self.rtc.disconnect(),
            Ev::Connected => self.connected = true,
            Ev::MediaAdded(m) if m.kind == MediaKind::Audio => {
                self.audio = self.rtc.writer(m.mid).and_then(|w| {
                    let p = w.payload_params().find(|p| p.spec().codec == Codec::Opus)?;
                    Some((m.mid, p.pt()))
                });
            }
            Ev::MediaAdded(m) => {
                self.video = self.rtc.writer(m.mid).and_then(|w| {
                    let h264 = |p: &&str0m::format::PayloadParams| {
                        p.spec().codec == Codec::H264 && p.spec().format.packetization_mode == Some(1)
                    };
                    // Profil Main de preference, puisque c'est ce que l'on encode.
                    let main = w
                        .payload_params()
                        .filter(h264)
                        .find(|p| p.spec().format.profile_level_id.is_some_and(|x| x >> 16 == 0x4d));
                    main.or_else(|| w.payload_params().find(h264)).map(|p| (m.mid, p.pt()))
                });
            }
            Ev::KeyframeRequest(_) => {
                sh.keyframe.store(true, Relaxed);
                sh.engine_wake.set();
            }
            Ev::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                self.kbps = (estimate.as_f64() / 1000.0) as u32;
                log!("{} ms : debit estime {} kbit/s", self.born.elapsed().as_millis(), self.kbps);
            }
            _ => {}
        }
    }

    /// Vide les sorties de str0m et memorise la prochaine echeance.
    fn pump(&mut self, sock: &UdpSocket, sh: &Shared) {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    self.next = t;
                    return;
                }
                Ok(Output::Transmit(t)) => {
                    let _ = sock.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => self.on_event(e, sh),
                Err(_) => {
                    self.rtc.disconnect();
                    return;
                }
            }
        }
    }

    fn input(&mut self, i: Input, sock: &UdpSocket, sh: &Shared) {
        if self.rtc.handle_input(i).is_err() {
            self.rtc.disconnect();
        }
        self.pump(sock, sh);
    }
}

pub fn run(sock: UdpSocket, sh: Arc<Shared>, media: Receiver<Media>, joins: Receiver<Join>, max_kbps: u32) {
    let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let (Ok(readable), Ok(timer)) = (Event::new(), Timer::new()) else { return };
    unsafe {
        // Passe aussi le socket en mode non bloquant.
        WSAEventSelect(SOCKET(sock.as_raw_socket() as usize), Some(WSAEVENT(readable.0 .0 as isize)), FD_READ as i32);
    }
    crate::sync::boost();
    let mut peers: Vec<Peer> = Vec::new();
    let mut routes: HashMap<IpAddr, IpAddr> = HashMap::new();
    let mut buf = vec![0u8; 2048];

    while !sh.stop.load(Relaxed) {
        while let Ok(j) = joins.try_recv() {
            let r = if peers.len() >= MAX_VIEWERS {
                Err(FULL.to_string())
            } else {
                let public = *sh.public.lock().unwrap();
                join(&j.offer, port, public, j.lan, max_kbps).map(|(rtc, answer)| {
                    let now = Instant::now();
                    peers.push(Peer { rtc, video: None, audio: None, connected: false, started: false, born: now, kbps: START_KBPS, lan: j.lan, next: now });
                    answer
                })
            };
            let _ = j.reply.send(r);
        }

        loop {
            match sock.recv_from(&mut buf) {
                Ok((n, source)) => {
                    let Ok(contents) = buf[..n].try_into() else { continue };
                    if routes.len() > 256 {
                        routes.clear();
                    }
                    let ip = *routes
                        .entry(source.ip())
                        .or_insert_with(|| local_ip_for(source).unwrap_or(source.ip()));
                    let r = Receive { proto: Protocol::Udp, source, destination: SocketAddr::new(ip, port), contents };
                    let input = Input::Receive(Instant::now(), r);
                    if let Some(p) = peers.iter_mut().find(|p| p.rtc.accepts(&input)) {
                        p.input(input, &sock, &sh);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => {} // spectateur parti (ICMP)
                Err(_) => break,
            }
        }

        while let Ok(m) = media.try_recv() {
            let f = match m {
                Media::Image(f) => f,
                Media::Sound(s) => {
                    for p in peers.iter_mut().filter(|p| p.connected) {
                        let Some((mid, pt)) = p.audio else { continue };
                        if let Some(w) = p.rtc.writer(mid) {
                            let t = MediaTime::new(s.t48, Frequency::FORTY_EIGHT_KHZ);
                            let _ = w.write(pt, s.at, t, s.data.clone());
                        }
                        p.input(Input::Timeout(Instant::now()), &sock, &sh);
                    }
                    continue;
                }
            };
            for p in peers.iter_mut().filter(|p| p.connected) {
                let Some((mid, pt)) = p.video else { continue };
                // Un decodeur ne peut demarrer que sur une image cle.
                if !p.started && !crate::encoder::has_nal(&f.data, 5) {
                    continue;
                }
                if !p.started {
                    p.started = true;
                    // Avant la premiere image, seuls des paquets de sondage ont circule :
                    // l'estimation qui en sort est fausse (souvent dix fois trop basse).
                    if !p.lan {
                        p.rtc.bwe().reset(Bitrate::kbps(START_KBPS.min(max_kbps) as u64));
                        p.kbps = START_KBPS;
                    }
                }
                if let Some(w) = p.rtc.writer(mid) {
                    let _ = w.write(pt, f.at, MediaTime::new(f.t90, Frequency::NINETY_KHZ), f.data.clone());
                }
                p.input(Input::Timeout(Instant::now()), &sock, &sh);
            }
        }

        let now = Instant::now();
        for p in peers.iter_mut().filter(|p| p.next <= now) {
            p.input(Input::Timeout(now), &sock, &sh);
        }
        peers.retain(|p| p.rtc.is_alive() && (p.connected || p.born.elapsed() < Duration::from_secs(20)));

        // Le debit suit le spectateur le moins bien connecte : on n'encode qu'une fois.
        let sound = if sh.sound_pid.load(Relaxed) != 0 { crate::audio::KBPS } else { 0 };
        let watching = peers.iter().filter(|p| p.connected && p.video.is_some());
        let est = watching.clone().map(|p| if p.lan { max_kbps } else { (p.kbps * 9 / 10).saturating_sub(sound) }).min();
        sh.target_kbps.store(est.unwrap_or(START_KBPS).clamp(300, max_kbps), Relaxed);
        let n = watching.count() as u32;
        let before = sh.viewers.swap(n, Relaxed);
        if n > before {
            sh.keyframe.store(true, Relaxed);
        }
        if n != before {
            sh.engine_wake.set();
            sh.audio_wake.set();
        }

        match peers.iter().map(|p| p.next).min() {
            Some(t) => {
                timer.arm(t.saturating_duration_since(Instant::now()));
                wait_any(&[readable.0, sh.net_wake.0, timer.0]);
            }
            None => wait_any(&[readable.0, sh.net_wake.0]),
        }
    }
    for p in peers.iter_mut() {
        let _ = p.rtc.close(); // previent les navigateurs tout de suite
        p.pump(&sock, &sh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::media::Direction;

    #[test]
    fn l_adresse_publique_est_annoncee_au_spectateur() {
        str0m::crypto::from_feature_flags().install_process_default();
        for lan in [false, true] {
            let mut viewer = RtcConfig::new().build(Instant::now());
            let mut api = viewer.sdp_api();
            api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            let (offer, _) = api.apply().unwrap();
            let public = "82.64.1.1:8787".parse().unwrap();
            let (_, answer) = join(&offer.to_sdp_string(), 8787, Some(public), lan, 8000).unwrap();
            assert!(answer.contains("82.64.1.1 8787"), "{answer}");
        }
    }
}
