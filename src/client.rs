//! Sessão do cliente numa sala: TCP (perfis/estado) + UDP (áudio via AudioEngine).

use crate::audio::{AudioCfg, AudioEngine};
use crate::proto::*;
use std::{
    net::{SocketAddr, TcpStream, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

#[derive(Debug)]
pub enum Event {
    Joined(PeerInfo),
    Left(u16),
    Updated(PeerInfo),
    Closed(String),
}

pub struct Welcome {
    pub slot: u16,
    pub room: String,
    pub peers: Vec<PeerInfo>,
    pub audio_notes: Vec<String>,
}

pub struct Client {
    pub slot: u16,
    tcp: Arc<Mutex<TcpStream>>,
    stop: Arc<AtomicBool>,
    audio: AudioEngine,
}

impl Client {
    pub fn connect(
        addr: SocketAddr,
        me: Profile,
        audio: AudioCfg,
        on_event: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Result<(Client, Welcome), String> {
        let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
            .map_err(|e| format!("Não consegui conectar em {addr}: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(3)));
        write_msg(&mut tcp, &C2S::Hello(me)).map_err(|e| e.to_string())?;
        let (slot, token, room, peers) = match read_msg::<_, S2C>(&mut tcp) {
            Ok(S2C::Welcome { slot, token, room, peers }) => (slot, token, room, peers),
            Ok(S2C::Full) => return Err("A sala está cheia.".into()),
            Ok(_) => return Err("Resposta inesperada da sala.".into()),
            Err(e) => return Err(format!("A sala não respondeu (confira se todos usam a mesma versão): {e}")),
        };

        let udp = Arc::new(UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?);
        let engine = AudioEngine::start(udp, addr, token, audio);
        let audio_notes = engine.notes.clone();

        let stop = Arc::new(AtomicBool::new(false));
        let writer = Arc::new(Mutex::new(tcp.try_clone().map_err(|e| e.to_string())?));

        // leitura do TCP
        {
            let (stop, on_event, shared) = (stop.clone(), on_event.clone(), engine.shared.clone());
            let mut rd = tcp;
            let _ = rd.set_read_timeout(Some(Duration::from_secs(20)));
            thread::Builder::new().name("client-tcp".into()).spawn(move || {
                let reason = loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match read_msg::<_, S2C>(&mut rd) {
                        Ok(S2C::Joined(p)) => on_event(Event::Joined(p)),
                        Ok(S2C::Updated(p)) => on_event(Event::Updated(p)),
                        Ok(S2C::Left(s)) => {
                            shared.remove_peer(s);
                            on_event(Event::Left(s));
                        }
                        Ok(_) => {}
                        Err(e) => break e.to_string(),
                    }
                };
                if !stop.swap(true, Ordering::Relaxed) {
                    on_event(Event::Closed(format!("Conexão com a sala encerrada ({reason}).")));
                }
            }).map_err(|e| e.to_string())?;
        }

        // ping
        {
            let (stop, w) = (stop.clone(), writer.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(5));
                    let mut s = w.lock().unwrap();
                    if write_msg(&mut *s, &C2S::Ping).is_err() {
                        break;
                    }
                }
            });
        }

        let c = Client { slot, tcp: writer, stop, audio: engine };
        Ok((c, Welcome { slot, room, peers, audio_notes }))
    }

    fn send(&self, m: &C2S) {
        let mut s = self.tcp.lock().unwrap();
        let _ = write_msg(&mut *s, m);
    }

    pub fn update_profile(&self, p: &Profile) {
        self.send(&C2S::Profile(p.clone()));
    }

    pub fn set_state(&self, muted: bool, deaf: bool) {
        self.audio.shared.muted.store(muted, Ordering::Relaxed);
        self.audio.shared.deaf.store(deaf, Ordering::Relaxed);
        self.send(&C2S::State { muted, deaf });
    }

    /// Máscara de quem está falando (bit = slot, inclui você). Só lê atômicos.
    pub fn speaking_mask(&self) -> u32 {
        self.audio.shared.speaking_mask(self.slot)
    }

    /// Volume só para você (0 = mudo para mim, 1 = normal, 2 = dobro).
    pub fn set_gain(&self, slot: u16, gain: f32) {
        self.audio.shared.set_gain(slot, gain);
    }

    pub fn leave(&self) {
        if !self.stop.swap(true, Ordering::Relaxed) {
            self.send(&C2S::Bye);
            let s = self.tcp.lock().unwrap();
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        self.audio.shutdown();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;
    use std::sync::mpsc;

    #[test]
    fn two_clients_see_each_other_and_audio_is_relayed() {
        let host = Host::start("teste".into(), 47000).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", host.port).parse().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let cb: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(move |e| {
            let _ = tx.lock().unwrap().send(format!("{e:?}"));
        });
        let prof = |n: &str| Profile { name: n.into(), avatar: vec![1, 2, 3], banner: vec![], color: 0x4BE3A8 };

        let (a, wa) = Client::connect(addr, prof("ana"), AudioCfg::default(), cb.clone()).unwrap();
        assert_eq!(wa.room, "teste");
        assert!(wa.peers.is_empty());
        let (b, wb) = Client::connect(addr, prof("beto"), AudioCfg::default(), cb.clone()).unwrap();
        assert_eq!(wb.peers.len(), 1);
        assert_eq!(wb.peers[0].profile.name, "ana");

        let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(ev.contains("Joined") && ev.contains("beto"), "{ev}");
        assert_eq!(host.users(), 2);

        // perfil atualizado chega ao outro lado
        b.update_profile(&prof("beto2"));
        let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(ev.contains("Updated") && ev.contains("beto2"), "{ev}");

        // áudio: A manda um pacote Opus "na mão", B decodifica
        let mut enc = opus::Encoder::new(48000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        let frame: Vec<f32> = (0..960).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let mut out = [0u8; 400];
        let n = enc.encode_float(&frame, &mut out).unwrap();
        thread::sleep(Duration::from_millis(1300)); // keepalives registram o UDP de A e B
        for s in 1..=4 {
            a.audio.send_opus_for_test(s, &out[..n]);
        }
        thread::sleep(Duration::from_millis(100)); // o indicador vale por 300 ms
        assert!(b.speaking_mask() & (1 << a.slot) != 0, "B não recebeu o áudio de A pelo relay");
        assert!(a.speaking_mask() & (1 << b.slot) == 0);

        a.leave();
        let mut saw_left = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if ev.contains("Left") {
                saw_left = true;
                break;
            }
        }
        assert!(saw_left);
        assert_eq!(host.users(), 1);
        host.stop();
    }
}
