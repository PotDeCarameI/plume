//! Un partage : assemble moteur, reseau, page web et ouverture de la box.
use crate::engine::{self, Quality};
use crate::gpu::Source;
use crate::sync::Event;
use crate::{audio, http, net};
use igd_next::PortMappingProtocol::{TCP, UDP};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{spawn, JoinHandle};
use std::time::Duration;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

pub const PORT: u16 = 8787;

pub struct Shared {
    pub stop: AtomicBool,
    pub viewers: AtomicU32,
    pub target_kbps: AtomicU32,
    pub keyframe: AtomicBool,
    pub engine_wake: Event,
    pub net_wake: Event,
    pub audio_wake: Event,
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    /// Le partage a-t-il du son ?
    pub sound: bool,
    pub sound_error: Mutex<String>,
    pub key: String,
    pub info: Mutex<String>,
    pub public: Mutex<Option<SocketAddr>>,
    /// Etat de l'acces Internet, en clair pour l'utilisateur.
    pub internet: Mutex<String>,
    /// Ouverture de la box en cours : le lien definitif n'est pas encore connu.
    pub opening: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl Shared {
    pub fn fail(&self, msg: String) {
        *self.error.lock().unwrap() = Some(msg);
        self.halt();
    }
    fn halt(&self) {
        self.stop.store(true, Relaxed);
        self.engine_wake.set();
        self.net_wake.set();
        self.audio_wake.set();
    }
}

pub struct Share {
    pub sh: Arc<Shared>,
    pub port: u16,
    threads: Vec<JoinHandle<()>>,
    upnp_stop: Option<Sender<()>>,
}

fn random_key() -> Result<String, String> {
    let mut b = [0u8; 16];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|e| e.message())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Meme numero de port en TCP (page) et UDP (video) : un seul port a ouvrir.
fn bind() -> Result<(TcpListener, UdpSocket, u16), String> {
    let mut last = String::new();
    for p in PORT..PORT + 10 {
        match (TcpListener::bind(("0.0.0.0", p)), UdpSocket::bind(("0.0.0.0", p))) {
            (Ok(t), Ok(u)) => return Ok((t, u, p)),
            (Err(e), _) | (_, Err(e)) => last = e.to_string(),
        }
    }
    Err(format!("Aucun port libre : {last}"))
}

impl Share {
    /// `sound` : processus dont on partage le son.
    pub fn start(src: Source, q: Quality, internet: bool, sound: Option<u32>) -> Result<Self, String> {
        let ev = || Event::new().map_err(|e| e.message());
        let (tcp, udp, port) = bind()?;
        let sh = Arc::new(Shared {
            stop: AtomicBool::new(false),
            viewers: AtomicU32::new(0),
            target_kbps: AtomicU32::new(q.kbps / 2),
            keyframe: AtomicBool::new(false),
            engine_wake: ev()?,
            net_wake: ev()?,
            audio_wake: ev()?,
            sound: sound.is_some(),
            sound_error: Mutex::default(),
            frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            key: random_key()?,
            info: Mutex::default(),
            // PLUME_PUBLIC=ip:port : fausse adresse publique (tests).
            public: Mutex::new(std::env::var("PLUME_PUBLIC").ok().and_then(|v| v.parse().ok())),
            internet: Mutex::default(),
            opening: AtomicBool::new(internet),
            error: Mutex::default(),
        });
        let (ftx, frx) = channel();
        let (jtx, jrx) = channel();
        let (a, b, c) = (sh.clone(), sh.clone(), sh.clone());
        let atx = ftx.clone();
        let mut threads = vec![
            spawn(move || engine::run(src, q, a, ftx)),
            spawn(move || net::run(udp, b, frx, jrx, q.kbps)),
            spawn(move || http::run(tcp, c, jtx)),
        ];
        if let Some(pid) = sound {
            let s = sh.clone();
            threads.push(spawn(move || audio::run(pid, s, atx)));
        }
        let mut upnp_stop = None;
        if internet {
            let (tx, rx) = channel();
            let s = sh.clone();
            threads.push(spawn(move || upnp(s, port, rx)));
            upnp_stop = Some(tx);
        }
        Ok(Self { sh, port, threads, upnp_stop })
    }

    /// Lien a envoyer : public si la box a accepte, sinon reseau local.
    pub fn link(&self) -> String {
        let public = *self.sh.public.lock().unwrap();
        let addr = public.unwrap_or_else(|| {
            let ip = net::local_ips().first().copied().unwrap_or(IpAddr::from([127, 0, 0, 1]));
            SocketAddr::new(ip, self.port)
        });
        // La cle est dans le fragment : elle n'apparait ni dans l'URL demandee ni dans un referent.
        format!("http://{addr}/#{}", self.sh.key)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.sh.halt();
        self.upnp_stop.take();
        // Debloque accept().
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(500));
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            let cgnat = o[0] == 100 && (64..128).contains(&o[1]);
            !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() || cgnat)
        }
        IpAddr::V6(_) => false,
    }
}

/// Ouvre le port sur la box le temps du partage, puis le referme.
fn upnp(sh: Arc<Shared>, port: u16, stop: std::sync::mpsc::Receiver<()>) {
    let say = |s: String| {
        *sh.internet.lock().unwrap() = s;
        sh.opening.store(false, Relaxed);
    };
    let Some(ip) = net::local_ip_for(([8, 8, 8, 8], 53).into()) else {
        return say("Pas de connexion Internet.".into());
    };
    let mut opt = igd_next::SearchOptions::default();
    opt.bind_addr = SocketAddr::new(ip, 0);
    opt.timeout = Some(Duration::from_secs(4));
    let Ok(gw) = igd_next::search_gateway(opt) else {
        return say(format!("Box sans UPnP : redirige le port {port} (TCP et UDP) vers ce PC."));
    };
    let local = SocketAddr::new(ip, port);
    let map = |lease: u32| {
        gw.add_port(TCP, port, local, lease, "Plume")?;
        gw.add_port(UDP, port, local, lease, "Plume").inspect_err(|_| {
            let _ = gw.remove_port(TCP, port);
        })
    };
    // Bail court : la box referme seule si le PC s'eteint. Certaines n'acceptent que l'illimite (0).
    let mut lease = 3600;
    if map(lease).is_err() {
        lease = 0;
        if let Err(e) = map(0) {
            return say(format!("La box a refusé d'ouvrir le port ({e})."));
        }
    }
    match gw.get_external_ip() {
        Ok(ext) if is_public(ext) => {
            *sh.public.lock().unwrap() = Some(SocketAddr::new(ext, port));
            say("Le lien marche partout, même en 4G.".into());
        }
        _ => say("IP partagée par ton opérateur (CGNAT) : utilise Tailscale.".into()),
    }
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(Duration::from_secs(1500)) {
        if lease > 0 {
            let _ = map(lease);
        }
    }
    let _ = gw.remove_port(TCP, port);
    let _ = gw.remove_port(UDP, port);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconnait_les_ip_publiques() {
        assert!(is_public([82, 64, 1, 1].into()));
        for ip in [[192, 168, 1, 2], [100, 70, 0, 1], [10, 0, 0, 1]] {
            assert!(!is_public(ip.into()));
        }
    }
    #[test]
    fn cle_unique_128_bits() {
        let (a, b) = (random_key().unwrap(), random_key().unwrap());
        assert!(a.len() == 32 && a != b);
    }
}
