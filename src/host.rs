//! Servidor da sala: controle por TCP + retransmissão de áudio por UDP (mesma porta).
//! O anfitrião também entra como cliente (127.0.0.1), então não há caminho de código especial.

use crate::proto::*;
use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

struct Peer {
    info: PeerInfo,
    tcp: TcpStream,
    udp: Option<SocketAddr>,
}

#[derive(Default)]
struct State {
    peers: HashMap<u16, Peer>,
    by_token: HashMap<u32, u16>,
}

pub struct Host {
    pub port: u16,
    pub room_id: u64,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
}

fn send_to(peer: &Peer, msg: &S2C) {
    let mut s = &peer.tcp;
    let _ = write_msg(&mut s, msg);
}

fn broadcast(st: &State, msg: &S2C, except: Option<u16>) {
    for (slot, p) in &st.peers {
        if Some(*slot) != except {
            send_to(p, msg);
        }
    }
}

impl Host {
    pub fn start(name: String, preferred_port: u16) -> io::Result<Host> {
        let mut bound = None;
        for p in preferred_port..preferred_port.saturating_add(20) {
            let tcp = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p));
            let udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p));
            if let (Ok(t), Ok(u)) = (tcp, udp) {
                bound = Some((p, t, u));
                break;
            }
        }
        let (port, listener, udp) = bound
            .ok_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "nenhuma porta livre para a sala"))?;
        listener.set_nonblocking(true)?;
        udp.set_read_timeout(Some(Duration::from_millis(200)))?;

        let host = Host {
            port,
            room_id: rand_u64(),
            stop: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(State::default())),
        };

        // aceita conexões
        {
            let (stop, state, room) = (host.stop.clone(), host.state.clone(), name);
            thread::Builder::new().name("host-accept".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((s, _)) => {
                            let (st, stop, room) = (state.clone(), stop.clone(), room.clone());
                            thread::spawn(move || serve_client(s, st, stop, room));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50))
                        }
                        Err(_) => thread::sleep(Duration::from_millis(200)),
                    }
                }
            })?;
        }

        // retransmissão de áudio
        {
            let (stop, state) = (host.stop.clone(), host.state.clone());
            thread::Builder::new().name("host-udp".into()).spawn(move || {
                let mut buf = [0u8; 1500];
                let mut out = [0u8; 1500];
                while !stop.load(Ordering::Relaxed) {
                    let Ok((n, src)) = udp.recv_from(&mut buf) else { continue };
                    if n < 8 {
                        continue;
                    }
                    let token = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                    let mut st = state.lock().unwrap();
                    let Some(&slot) = st.by_token.get(&token) else { continue };
                    if let Some(p) = st.peers.get_mut(&slot) {
                        p.udp = Some(src); // registra/atualiza (também serve de keepalive)
                    }
                    if n == 8 {
                        continue; // keepalive
                    }
                    out[0..2].copy_from_slice(&slot.to_le_bytes());
                    out[2..6].copy_from_slice(&buf[4..8]);
                    out[6..6 + (n - 8)].copy_from_slice(&buf[8..n]);
                    for (s, p) in st.peers.iter() {
                        if *s != slot {
                            if let Some(a) = p.udp {
                                let _ = udp.send_to(&out[..6 + (n - 8)], a);
                            }
                        }
                    }
                }
            })?;
        }
        Ok(host)
    }

    #[cfg(test)]
    pub fn users(&self) -> u16 {
        self.state.lock().unwrap().peers.len() as u16
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let st = self.state.lock().unwrap();
        for p in st.peers.values() {
            let _ = p.tcp.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn serve_client(stream: TcpStream, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>, room: String) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut rd = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };

    let profile = match read_msg::<_, C2S>(&mut rd) {
        Ok(C2S::Hello(p)) => p.sanitized(),
        _ => return,
    };

    let (slot, token) = {
        let mut st = state.lock().unwrap();
        if st.peers.len() >= MAX_PEERS {
            let mut s = &stream;
            let _ = write_msg(&mut s, &S2C::Full);
            return;
        }
        // menor slot livre: slots ficam em 1..=MAX_PEERS (< 32), o que permite máscara de bits
        let Some(slot) = (1..=MAX_PEERS as u16).find(|s| !st.peers.contains_key(s)) else { return };
        let token = loop {
            let t = rand_u64() as u32;
            if t != 0 && !st.by_token.contains_key(&t) {
                break t;
            }
        };
        let info = PeerInfo { slot, profile, muted: false, deaf: false };
        let others: Vec<PeerInfo> = st.peers.values().map(|p| p.info.clone()).collect();
        let me = Peer { info: info.clone(), tcp: stream.try_clone().unwrap(), udp: None };
        send_to(
            &me,
            &S2C::Welcome { slot, token, room, peers: others },
        );
        broadcast(&st, &S2C::Joined(info), None);
        st.by_token.insert(token, slot);
        st.peers.insert(slot, me);
        (slot, token)
    };

    let _ = rd.set_read_timeout(Some(Duration::from_secs(25)));
    while !stop.load(Ordering::Relaxed) {
        let msg: C2S = match read_msg(&mut rd) {
            Ok(m) => m,
            Err(_) => break,
        };
        let mut st = state.lock().unwrap();
        match msg {
            C2S::Ping => {
                if let Some(p) = st.peers.get(&slot) {
                    send_to(p, &S2C::Pong);
                }
            }
            C2S::Profile(p) => {
                if let Some(peer) = st.peers.get_mut(&slot) {
                    peer.info.profile = p.sanitized();
                    let info = peer.info.clone();
                    broadcast(&st, &S2C::Updated(info), None);
                }
            }
            C2S::State { muted, deaf } => {
                if let Some(peer) = st.peers.get_mut(&slot) {
                    peer.info.muted = muted;
                    peer.info.deaf = deaf;
                    let info = peer.info.clone();
                    broadcast(&st, &S2C::Updated(info), Some(slot));
                }
            }
            C2S::Bye => break,
            C2S::Hello(_) => {}
        }
    }

    let mut st = state.lock().unwrap();
    st.peers.remove(&slot);
    st.by_token.remove(&token);
    broadcast(&st, &S2C::Left(slot), None);
}
