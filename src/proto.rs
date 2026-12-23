//! Protocolo de rede do Waiting Room.
//!
//! * Controle: TCP, mensagens `u32 LE (tamanho) + bincode`.
//! * Áudio: UDP, mesmo número de porta do TCP da sala.
//!   - cliente -> sala: `[token u32][seq u32][opus...]` (payload vazio = keepalive)
//!   - sala -> cliente: `[slot u16][seq u32][opus...]`

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;

pub const DISCOVERY_PORT: u16 = 45872;
pub const ROOM_PORT: u16 = 45873;
pub const DISC_MAGIC: u32 = 0x5752_4D31; // "WRM1"
pub const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 45, 87);
pub const MAX_PEERS: usize = 16;
/// Precisa caber o `Welcome` de uma sala cheia (todos os perfis com imagens no limite).
pub const MAX_FRAME: usize = MAX_PEERS * 2 * MAX_IMAGE + 64 * 1024;
pub const MAX_IMAGE: usize = 160 * 1024;
pub const MAX_NAME: usize = 32;

/// Porta de descoberta (pode ser trocada por WR_DISC_PORT, útil em testes).
pub fn disc_port() -> u16 {
    std::env::var("WR_DISC_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DISCOVERY_PORT)
}

#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
pub struct Profile {
    pub name: String,
    /// JPEG 256x256 (vazio = sem foto)
    pub avatar: Vec<u8>,
    /// JPEG 1920x160 (vazio = sem banner)
    pub banner: Vec<u8>,
    /// cor (0xRRGGBB) do seu indicador de fala, vista pelos outros
    pub color: u32,
}

impl Profile {
    /// Limita tamanhos vindos da rede (nunca confiar no outro lado).
    pub fn sanitized(mut self) -> Profile {
        self.name = self.name.trim().chars().take(MAX_NAME).collect();
        if self.name.is_empty() {
            self.name = "Convidado".into();
        }
        if self.avatar.len() > MAX_IMAGE {
            self.avatar.clear();
        }
        if self.banner.len() > MAX_IMAGE {
            self.banner.clear();
        }
        self.color &= 0x00FF_FFFF;
        self
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct PeerInfo {
    pub slot: u16,
    pub profile: Profile,
    pub muted: bool,
    pub deaf: bool,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum C2S {
    Hello(Profile),
    Profile(Profile),
    State { muted: bool, deaf: bool },
    Ping,
    Bye,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum S2C {
    Welcome {
        slot: u16,
        token: u32,
        room: String,
        peers: Vec<PeerInfo>,
    },
    Joined(PeerInfo),
    Left(u16),
    Updated(PeerInfo),
    Full,
    Pong,
}

pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let body = bincode::serialize(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut buf = Vec::with_capacity(body.len() + 4);
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf)?;
    w.flush()
}

pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "mensagem grande demais"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    bincode::deserialize(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Número aleatório sem dependências extras (chaves aleatórias do SO).
pub fn rand_u64() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    );
    h.finish()
}
