//! Busca de salas.
//!
//! Diferenças em relação ao broadcast simples da primeira versão:
//!  * **Query/Reply**: quem procura manda uma consulta e os anfitriões respondem
//!    na hora por unicast. A lista enche em ~100 ms, sem esperar o anúncio periódico.
//!  * **Por interface**: broadcast direcionado (192.168.x.255) + multicast em cada
//!    placa de rede (o 255.255.255.255 só sai pela interface padrão no Windows).
//!  * **VPN**: VPNs quase nunca repassam broadcast, então a consulta também vai por
//!    unicast para (a) IPs/faixas salvos, (b) varredura da sub-rede das interfaces
//!    detectadas como VPN (tun/wg/tailscale/zerotier/radmin/hamachi...).
//!  * Anúncio periódico também por unicast para os IPs salvos (funciona em VPN
//!    mesmo sem ninguém consultar).

use crate::proto::*;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockAddr, SockRef, Socket, Type};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RoomAd {
    pub id: u64,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub users: u16,
    pub max: u16,
}

#[derive(Serialize, Deserialize)]
enum Disc {
    Query,
    Announce(RoomAd),
    /// a sala foi fechada (novo no fim do enum: versões antigas só ignoram)
    Gone(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Lan,
    Vpn,
    Saved,
}

#[derive(Clone, Debug)]
pub struct Found {
    pub ad: RoomAd,
    pub ip: Ipv4Addr,
    pub seen: Instant,
    pub via: Via,
}

#[derive(Clone, Debug)]
pub struct Iface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub broadcast: Option<Ipv4Addr>,
    pub vpn: bool,
}

impl Iface {
    fn contains(&self, ip: Ipv4Addr) -> bool {
        let mask = if self.prefix == 0 { 0 } else { u32::MAX << (32 - self.prefix as u32) };
        (u32::from(self.ip) & mask) == (u32::from(ip) & mask)
    }
}

fn looks_like_vpn(name: &str, ip: Ipv4Addr) -> bool {
    let n = name.to_lowercase();
    let starts = ["tun", "tap", "wg", "zt", "ppp", "utun", "tailscale", "wt"];
    let has = [
        "vpn", "wireguard", "zerotier", "hamachi", "radmin", "proton", "nord", "mullvad",
        "openvpn", "tailscale", "wintun",
    ];
    let o = ip.octets();
    // 100.64.0.0/10 (Tailscale), 25.x (Hamachi), 26.x (Radmin)
    let range = (o[0] == 100 && (o[1] & 0xC0) == 64) || o[0] == 25 || o[0] == 26;
    starts.iter().any(|s| n.starts_with(s)) || has.iter().any(|s| n.contains(s)) || range
}

pub fn interfaces() -> Vec<Iface> {
    let mut out = vec![];
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if i.is_loopback() {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4) = &i.addr {
            if v4.ip.is_link_local() {
                continue;
            }
            out.push(Iface {
                vpn: looks_like_vpn(&i.name, v4.ip),
                name: i.name.clone(),
                ip: v4.ip,
                prefix: v4.prefixlen,
                broadcast: v4.broadcast,
            });
        }
    }
    out
}

/// "10.0.0.5", "10.0.0.5:45872" ou "10.0.0.0/24" -> endereços de descoberta.
/// `all_hosts=false` ignora faixas (CIDR), usado nos anúncios periódicos.
pub fn expand_target(t: &str, all_hosts: bool) -> Vec<SocketAddr> {
    let t = t.trim();
    let port = disc_port();
    if let Some((ip, bits)) = t.split_once('/') {
        if !all_hosts {
            return vec![];
        }
        let (Ok(ip), Ok(bits)) = (ip.trim().parse::<Ipv4Addr>(), bits.trim().parse::<u32>()) else {
            return vec![];
        };
        if bits > 32 {
            return vec![];
        }
        return subnet_hosts(ip, bits as u8, 1022)
            .into_iter()
            .map(|h| SocketAddr::new(IpAddr::V4(h), port))
            .collect();
    }
    if let Ok(sa) = t.parse::<SocketAddr>() {
        return vec![sa];
    }
    if let Ok(ip) = t.parse::<Ipv4Addr>() {
        return vec![SocketAddr::new(IpAddr::V4(ip), port)];
    }
    vec![]
}

fn subnet_hosts(ip: Ipv4Addr, prefix: u8, limit: usize) -> Vec<Ipv4Addr> {
    // faixas enormes (ex.: 100.64.0.0/10) são reduzidas ao /24 do próprio IP
    let prefix = if (32 - prefix as u32) > 10 { 24 } else { prefix };
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
    let net = u32::from(ip) & mask;
    let size = 1u64 << (32 - prefix as u32);
    let mut v = vec![];
    for i in 1..size.saturating_sub(1) {
        if v.len() >= limit {
            break;
        }
        v.push(Ipv4Addr::from(net + i as u32));
    }
    v
}

pub struct Discovery {
    sock: Arc<UdpSocket>,
    send_lock: Arc<Mutex<()>>,
    rooms: Arc<Mutex<HashMap<String, Found>>>,
    hosted: Arc<Mutex<Option<RoomAd>>>,
    targets: Arc<Mutex<Vec<String>>>,
    /// salas fechadas há pouco: anúncios atrasados delas são ignorados
    gone: Mutex<HashMap<u64, Instant>>,
    stop: Arc<AtomicBool>,
}

fn encode(d: &Disc) -> Vec<u8> {
    let mut v = DISC_MAGIC.to_le_bytes().to_vec();
    v.extend(bincode::serialize(d).unwrap_or_default());
    v
}

fn decode(b: &[u8]) -> Option<Disc> {
    if b.len() < 5 || b[..4] != DISC_MAGIC.to_le_bytes() {
        return None;
    }
    bincode::deserialize(&b[4..]).ok()
}

impl Discovery {
    pub fn start() -> io::Result<Arc<Discovery>> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_reuse_address(true)?;
        #[cfg(unix)]
        let _ = s.set_reuse_port(true);
        s.set_broadcast(true)?;
        s.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, disc_port())))?;
        let sock: UdpSocket = s.into();
        sock.set_read_timeout(Some(Duration::from_millis(250)))?;
        let d = Arc::new(Discovery {
            sock: Arc::new(sock),
            send_lock: Arc::new(Mutex::new(())),
            rooms: Default::default(),
            hosted: Default::default(),
            targets: Default::default(),
            gone: Default::default(),
            stop: Default::default(),
        });
        d.join_multicast();
        let me = d.clone();
        thread::Builder::new()
            .name("discovery".into())
            .spawn(move || me.run())?;
        Ok(d)
    }

    fn join_multicast(&self) {
        for i in interfaces() {
            let _ = self.sock.join_multicast_v4(&MULTICAST_GROUP, &i.ip);
        }
    }

    pub fn set_hosted(&self, ad: Option<RoomAd>) {
        *self.hosted.lock().unwrap() = ad;
    }

    /// Fecha a sua sala: para de anunciar e tira do cache local (sem usar a rede).
    pub fn retire(&self, id: u64) {
        *self.hosted.lock().unwrap() = None;
        self.forget(id);
    }

    /// Avisa os outros que a sala fechou. Pode demorar: chamar fora da interface.
    pub fn announce_gone(&self, id: u64) {
        self.send_everywhere(&Disc::Gone(id), false, false);
    }

    fn forget(&self, id: u64) {
        let mut gone = self.gone.lock().unwrap();
        gone.retain(|_, t| t.elapsed() < Duration::from_secs(30));
        gone.insert(id, Instant::now());
        drop(gone);
        self.rooms.lock().unwrap().retain(|_, f| f.ad.id != id);
    }

    pub fn update_users(&self, users: u16) {
        if let Some(ad) = self.hosted.lock().unwrap().as_mut() {
            ad.users = users;
        }
    }

    pub fn set_targets(&self, t: Vec<String>) {
        *self.targets.lock().unwrap() = t;
    }


    /// Salas vistas recentemente (uma por sala), mais recentes primeiro.
    pub fn snapshot(&self) -> Vec<Found> {
        let mut by_id: HashMap<u64, Found> = HashMap::new();
        for f in self.rooms.lock().unwrap().values() {
            match by_id.get(&f.ad.id) {
                Some(old) if old.seen >= f.seen => {}
                _ => {
                    by_id.insert(f.ad.id, f.clone());
                }
            }
        }
        let mut v: Vec<Found> = by_id.into_values().collect();
        v.sort_by(|a, b| a.ad.name.to_lowercase().cmp(&b.ad.name.to_lowercase()));
        v
    }

    /// Dispara uma consulta imediata. `sweep` também varre as sub-redes (mais pacotes).
    pub fn scan(self: &Arc<Self>, sweep: bool) {
        self.join_multicast();
        let me = self.clone();
        thread::spawn(move || me.send_everywhere(&Disc::Query, sweep, true));
    }

    fn raw_send(&self, data: &[u8], to: SocketAddr) {
        let _ = self.sock.send_to(data, to);
    }

    fn send_everywhere(&self, d: &Disc, sweep: bool, ranges: bool) {
        let data = encode(d);
        let port = disc_port();
        let _g = self.send_lock.lock().unwrap();
        let sref = SockRef::from(&*self.sock);
        let ifs = interfaces();
        for i in &ifs {
            if let Some(b) = i.broadcast {
                self.raw_send(&data, SocketAddr::new(IpAddr::V4(b), port));
            }
            let _ = sref.set_multicast_if_v4(&i.ip);
            self.raw_send(&data, SocketAddr::new(IpAddr::V4(MULTICAST_GROUP), port));
            if sweep {
                for h in subnet_hosts(i.ip, i.prefix, 1022) {
                    if h != i.ip {
                        self.raw_send(&data, SocketAddr::new(IpAddr::V4(h), port));
                    }
                }
            }
        }
        // mesma máquina (útil para testes e para duas instâncias)
        self.raw_send(&data, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
        let targets = self.targets.lock().unwrap().clone();
        for t in targets {
            for a in expand_target(&t, ranges && sweep) {
                self.raw_send(&data, a);
            }
        }
    }

    fn classify(&self, ip: Ipv4Addr) -> Via {
        if let Some(i) = interfaces().iter().find(|i| i.contains(ip)) {
            return if i.vpn { Via::Vpn } else { Via::Lan };
        }
        Via::Saved
    }

    fn run(self: Arc<Self>) {
        let mut buf = [0u8; 2048];
        let mut last_announce = Instant::now() - Duration::from_secs(60);
        while !self.stop.load(Ordering::Relaxed) {
            match self.sock.recv_from(&mut buf) {
                Ok((n, SocketAddr::V4(src))) => {
                    if let Some(d) = decode(&buf[..n]) {
                        self.handle(d, src);
                    }
                }
                Ok(_) => {}
                Err(_) => {} // timeout
            }
            if last_announce.elapsed() >= Duration::from_secs(4) {
                last_announce = Instant::now();
                let ad = self.hosted.lock().unwrap().clone();
                if let Some(ad) = ad {
                    self.send_everywhere(&Disc::Announce(ad), false, false);
                }
            }
            self.rooms
                .lock()
                .unwrap()
                .retain(|_, f| f.seen.elapsed() < Duration::from_secs(14));
        }
    }

    fn handle(&self, d: Disc, src: SocketAddrV4) {
        match d {
            Disc::Query => {
                let ad = self.hosted.lock().unwrap().clone();
                if let Some(ad) = ad {
                    // resposta direta: não depende de broadcast voltar
                    self.raw_send(&encode(&Disc::Announce(ad)), SocketAddr::V4(src));
                }
            }
            Disc::Gone(id) => self.forget(id),
            Disc::Announce(ad) => {
                if self.gone.lock().unwrap().get(&ad.id).is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
                    return;
                }
                let ip = *src.ip();
                let via = self.classify(ip);
                let key = format!("{}:{}", ip, ad.port);
                self.rooms.lock().unwrap().insert(
                    key,
                    Found { ad, ip, seen: Instant::now(), via },
                );
            }
        }
    }
}

/// Aceita "wr://ip:porta", "ip:porta" ou só "ip".
pub fn parse_invite(s: &str) -> Option<SocketAddr> {
    let s = s.trim().trim_start_matches("wr://").trim_end_matches('/');
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Some(a);
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, ROOM_PORT));
    }
    use std::net::ToSocketAddrs;
    if s.contains(':') {
        return s.to_socket_addrs().ok()?.next();
    }
    (s, ROOM_PORT).to_socket_addrs().ok()?.next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_forms() {
        assert_eq!(parse_invite("wr://10.0.0.2:5000").unwrap().port(), 5000);
        assert_eq!(parse_invite("10.0.0.2").unwrap().port(), ROOM_PORT);
        assert!(parse_invite("???").is_none());
    }

    #[test]
    fn cidr_expands() {
        assert_eq!(expand_target("10.0.0.0/24", true).len(), 254);
        assert!(expand_target("10.0.0.0/24", false).is_empty());
        assert_eq!(expand_target("10.0.0.7", false).len(), 1);
        // faixa gigante cai para /24
        assert_eq!(expand_target("100.64.0.0/10", true).len(), 254);
    }

    #[test]
    fn vpn_names() {
        assert!(looks_like_vpn("tailscale0", Ipv4Addr::new(100, 100, 1, 1)));
        assert!(looks_like_vpn("wg0", Ipv4Addr::new(10, 8, 0, 2)));
        assert!(!looks_like_vpn("eth0", Ipv4Addr::new(192, 168, 0, 5)));
    }

    #[test]
    fn query_gets_instant_reply() {
        std::env::set_var("WR_DISC_PORT", "45999");
        let d = Discovery::start().unwrap();
        d.set_hosted(Some(RoomAd { id: 42, name: "sala".into(), host: "eu".into(), port: 1234, users: 1, max: 16 }));
        d.scan(false);
        let t0 = Instant::now();
        loop {
            if d.snapshot().iter().any(|f| f.ad.id == 42) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(2), "sem resposta à consulta");
            thread::sleep(Duration::from_millis(20));
        }
        println!("resposta em {:?}", t0.elapsed());

        // fechar a sala some com ela na hora, e um anúncio atrasado não a ressuscita
        d.retire(42);
        assert!(d.snapshot().iter().all(|f| f.ad.id != 42), "sala fantasma no cache");
        let atrasado = RoomAd { id: 42, name: "sala".into(), host: "eu".into(), port: 1234, users: 1, max: 16 };
        d.handle(Disc::Announce(atrasado), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 45999));
        thread::sleep(Duration::from_millis(300));
        assert!(d.snapshot().iter().all(|f| f.ad.id != 42), "anúncio atrasado trouxe a sala de volta");
    }
}
