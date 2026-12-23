#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod client;
mod config;
mod discovery;
mod host;
mod img;
mod keys;
mod proto;
mod sounds;

use audio::AudioCfg;
use client::{Client, Event};
use sounds::Sound;
use config::Config;
use discovery::{Discovery, RoomAd, Via};
use host::Host;
use proto::{PeerInfo, Profile, MAX_PEERS};
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use winit::keyboard::{KeyCode, PhysicalKey};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::HashMap,
    net::SocketAddr,
    rc::Rc,
    sync::{
        atomic::{AtomicU16, AtomicU32, Ordering},
        Arc,
    },
    time::Duration,
};

slint::include_modules!();

type Buf = SharedPixelBuffer<Rgb8Pixel>;

/// Dados de uma pessoa já decodificados (podem ser montados fora da thread de UI).
struct PeerData {
    slot: u16,
    name: String,
    avatar: Option<Buf>,
    avatar_hover: Option<Buf>,
    banner: Option<Buf>,
    color: u32,
    muted: bool,
    deaf: bool,
}

/// Tamanho em pixels em que as imagens aparecem agora (definido pela thread de UI).
static BANNER_PX: AtomicU32 = AtomicU32::new(878);
static BANNER_H_PX: AtomicU32 = AtomicU32::new(60);
static AVATAR_PX: AtomicU32 = AtomicU32::new(40);

fn avatar_fit(bytes: &[u8]) -> Option<Buf> {
    let a = AVATAR_PX.load(Ordering::Relaxed);
    img::decode_fit(bytes, a, a)
}

/// versão um pouco maior, usada quando o mouse está em cima da foto
fn avatar_hover_fit(bytes: &[u8]) -> Option<Buf> {
    let a = AVATAR_PX.load(Ordering::Relaxed) * 11 / 10;
    img::decode_fit(bytes, a, a)
}

fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = (((a >> shift) & 255) as f32, ((b >> shift) & 255) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

fn luma(c: u32) -> f32 {
    (0.299 * ((c >> 16) & 255) as f32 + 0.587 * ((c >> 8) & 255) as f32 + 0.114 * (c & 255) as f32) / 255.0
}

/// Monta a paleta inteira a partir de uma cor base.
fn apply_theme(ui: &AppWindow, theme: u32) {
    // cores muito escuras sumiriam no fundo: clareia até dar leitura
    let mut accent = theme & 0xFF_FFFF;
    while luma(accent) < 0.35 {
        accent = mix(accent, 0xFFFFFF, 0.15);
    }
    let pal = ui.global::<Pal>();
    pal.set_accent(rgb(accent));
    let soft = rgb(accent);
    pal.set_accent_soft(Color::from_argb_u8(0x2a, soft.red(), soft.green(), soft.blue()));
    pal.set_on_accent(rgb(if luma(accent) > 0.5 { 0x14100c } else { 0xffffff }));
    pal.set_bg(rgb(mix(0x0d0f14, accent, 0.025)));
    pal.set_surface(rgb(mix(0x151922, accent, 0.04)));
    pal.set_surface_2(rgb(mix(0x1d2230, accent, 0.06)));
    pal.set_line(rgb(mix(0x272d3c, accent, 0.10)));
    pal.set_bar(rgb(mix(0x10131a, accent, 0.035)));
    ui.set_theme_color(rgb(theme));
}

fn banner_fit(bytes: &[u8]) -> Option<Buf> {
    img::decode_fit(bytes, BANNER_PX.load(Ordering::Relaxed), BANNER_H_PX.load(Ordering::Relaxed))
}

/// Recalcula os tamanhos a partir da janela. Devolve `true` se mudaram.
fn update_image_sizes(ui: &AppWindow) -> bool {
    let scale = ui.window().scale_factor();
    let mut width = ui.window().size().width as f32 / scale;
    if width < 1.0 {
        width = 940.0; // janela ainda não apareceu: usa a largura inicial (preferred-width)
    }
    // moldura = janela - 28 px de margem de cada lado - 6 px; 60 de altura; avatar 40
    let w = (((width - 62.0).max(100.0) * scale).round() as u32).min(img::BANNER.0 * 2);
    let h = (60.0 * scale).round() as u32;
    let a = (40.0 * scale).round() as u32;
    let old_w = BANNER_PX.swap(w, Ordering::Relaxed);
    let old_h = BANNER_H_PX.swap(h, Ordering::Relaxed);
    let old_a = AVATAR_PX.swap(a, Ordering::Relaxed);
    (old_w, old_h, old_a) != (w, h, a)
}

fn peer_data(i: &PeerInfo) -> PeerData {
    PeerData {
        slot: i.slot,
        name: i.profile.name.clone(),
        avatar: avatar_fit(&i.profile.avatar),
        avatar_hover: avatar_hover_fit(&i.profile.avatar),
        banner: banner_fit(&i.profile.banner),
        color: i.profile.color,
        muted: i.muted,
        deaf: i.deaf,
    }
}

fn to_item(d: PeerData, me: bool, speaking: bool) -> PeerItem {
    let (r, g, b) = img::tint(&d.name);
    PeerItem {
        slot: d.slot as i32,
        initial: d.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into()).into(),
        name: d.name.into(),
        has_avatar: d.avatar.is_some(),
        avatar: d.avatar.map(Image::from_rgb8).unwrap_or_default(),
        has_banner: d.banner.is_some(),
        banner: d.banner.map(Image::from_rgb8).unwrap_or_default(),
        tint: Color::from_rgb_u8(r, g, b),
        avatar_hover: d.avatar_hover.map(Image::from_rgb8).unwrap_or_default(),
        speak_color: rgb(d.color),
        volume: 1.0,
        local_muted: false,
        muted: d.muted,
        deaf: d.deaf,
        speaking,
        me,
    }
}

struct App {
    ui: slint::Weak<AppWindow>,
    cfg: Config,
    discovery: Option<Arc<Discovery>>,
    host: Option<Host>,
    client: Option<Client>,
    generation: u64,
    avatar: Vec<u8>,
    banner: Vec<u8>,
    muted: bool,
    deaf: bool,
    peers: Rc<VecModel<PeerItem>>,
    hosted_id: Option<u64>,
    mics: Vec<String>,
    speakers: Vec<String>,
    rooms_key: String,
    /// janela em foco? (o indicador de fala e a busca só trabalham com foco)
    focused: bool,
    last_mask: u32,
    speak_timer: slint::Timer,
    pending_crop: Option<(&'static str, image::DynamicImage)>,
    my_slot: Arc<AtomicU16>,
    /// JPEGs originais de cada pessoa, para redimensionar quando a janela mudar
    profiles: HashMap<u16, Profile>,
    resize_timer: slint::Timer,
    /// atalhos globais (só dentro de uma sala)
    listener: Option<keys::Listener>,
    /// ação cujo atalho está sendo gravado
    capturing: Option<usize>,
    capture: keys::Capture,
    /// microfone do medidor (só na aba Config, fora de chamada)
    monitor: Option<audio::Monitor>,
    meter_timer: slint::Timer,
    /// último (mudo, surdo) avisado com som
    sounded: (bool, bool),
    /// encerramento da sala em segundo plano (esperado ao fechar o app)
    closing: Option<std::thread::JoinHandle<()>>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App, &AppWindow) -> R) -> Option<R> {
    APP.with(|a| {
        let mut a = a.borrow_mut();
        let app = a.as_mut()?;
        let ui = app.ui.upgrade()?;
        Some(f(app, &ui))
    })
}

fn toast(ui: &AppWindow, msg: &str) {
    ui.set_toast(msg.into());
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(4), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_toast(SharedString::new());
        }
    });
}

impl App {
    fn profile(&self) -> Profile {
        Profile {
            name: self.cfg.name.clone(),
            avatar: self.avatar.clone(),
            banner: self.banner.clone(),
            color: self.cfg.speak,
        }
    }

    fn my_item(&self) -> PeerItem {
        let p = self.profile();
        let slot = self.client.as_ref().map(|c| c.slot).unwrap_or(0);
        to_item(
            PeerData {
                slot,
                name: p.name,
                avatar: avatar_fit(&p.avatar),
                avatar_hover: avatar_hover_fit(&p.avatar),
                banner: banner_fit(&p.banner),
                color: p.color,
                muted: self.muted,
                deaf: self.deaf,
            },
            true,
            false,
        )
    }

    /// Decodifica o perfil uma única vez; a prévia e a linha da chamada compartilham as mesmas imagens.
    fn refresh_me(&self, ui: &AppWindow) {
        let item = self.my_item();
        if let Some(c) = &self.client {
            if let Some(i) = self.peers.iter().position(|p| p.slot == c.slot as i32) {
                let mut row = item.clone();
                row.speaking = self.peers.row_data(i).map(|o| o.speaking).unwrap_or(false);
                self.peers.set_row_data(i, row);
            }
            c.update_profile(&self.profile());
        }
        ui.set_me(item);
        ui.set_name_input(self.cfg.name.clone().into());
    }

    fn audio_cfg(&self) -> AudioCfg {
        AudioCfg { enabled: true, mic: self.cfg.mic.clone(), speaker: self.cfg.speaker.clone() }
    }

    fn refresh_rooms(&mut self, ui: &AppWindow, force: bool) {
        let Some(d) = &self.discovery else { return };
        let own = self.hosted_id;
        let items: Vec<RoomItem> = d
            .snapshot()
            .iter()
            .filter(|f| Some(f.ad.id) != own)
            .map(|f| RoomItem {
                name: f.ad.name.clone().into(),
                host: f.ad.host.clone().into(),
                addr: format!("{}:{}", f.ip, f.ad.port).into(),
                users: f.ad.users as i32,
                max: f.ad.max as i32,
                via: match f.via {
                    Via::Lan => "LAN",
                    Via::Vpn => "VPN",
                    Via::Saved => "salvo",
                }
                .into(),
            })
            .collect();
        let key: String = items.iter().map(|r| format!("{}|{}|{};", r.addr, r.name, r.users)).collect();
        if force || key != self.rooms_key {
            self.rooms_key = key;
            let n = items.len();
            ui.set_rooms(ModelRc::new(VecModel::from(items)));
            ui.set_status(
                match n {
                    0 => "Procurando salas… (LAN e VPN)".to_string(),
                    1 => "1 sala encontrada".to_string(),
                    n => format!("{n} salas encontradas"),
                }
                .into(),
            );
        }
    }

    fn refresh_ifaces(&self, ui: &AppWindow) {
        let v: Vec<IfaceItem> = discovery::interfaces()
            .into_iter()
            .map(|i| IfaceItem { name: i.name.into(), ip: i.ip.to_string().into(), vpn: i.vpn })
            .collect();
        ui.set_ifaces(ModelRc::new(VecModel::from(v)));
        ui.set_vpn_peers(ModelRc::new(VecModel::from(
            self.cfg.peers.iter().map(|s| SharedString::from(s.as_str())).collect::<Vec<_>>(),
        )));
    }

    fn refresh_devices(&mut self, ui: &AppWindow) {
        let (m, s) = audio::list_devices();
        self.mics = m;
        self.speakers = s;
        let label = |sel: &str, all: &[String]| {
            if sel.is_empty() || !all.iter().any(|n| n == sel) {
                "Padrão do sistema".to_string()
            } else {
                sel.to_string()
            }
        };
        ui.set_mic_name(label(&self.cfg.mic, &self.mics).into());
        ui.set_speaker_name(label(&self.cfg.speaker, &self.speakers).into());
    }

    fn set_targets(&self) {
        if let Some(d) = &self.discovery {
            d.set_targets(self.cfg.peers.clone());
        }
    }

    fn leave_room(&mut self, ui: &AppWindow) {
        self.generation += 1;
        let client = self.client.take();
        let host = self.host.take();
        let id = self.hosted_id.take();
        if client.is_some() {
            sounds::play(Sound::Leave, &self.cfg.speaker);
        }
        self.sounded = (false, false);
        let discovery = self.discovery.clone();
        if let (Some(id), Some(d)) = (id, &discovery) {
            d.retire(id); // some do cache local na hora
        }
        // a rede pode demorar (avisos, conexões lentas): nada disso segura a interface
        if client.is_some() || host.is_some() || id.is_some() {
            let before = self.closing.take();
            self.closing = Some(std::thread::spawn(move || {
                if let Some(t) = before {
                    let _ = t.join();
                }
                if let Some(c) = client {
                    c.leave();
                }
                if let Some(h) = host {
                    h.stop();
                }
                if let (Some(id), Some(d)) = (id, discovery) {
                    d.announce_gone(id);
                }
            }));
        }
        self.speak_timer.stop();
        self.last_mask = 0;
        self.my_slot.store(0, Ordering::Relaxed);
        self.peers.set_vec(vec![]);
        self.profiles.clear();
        ui.set_menu_open(false);
        self.listener = None;
        audio::PTT_DOWN.store(false, Ordering::Relaxed);
        self.muted = false;
        self.deaf = false;
        ui.set_in_call(false);
        ui.set_hosting(false);
        ui.set_muted(false);
        ui.set_deaf(false);
        ui.set_busy(false);
        ui.set_notice(SharedString::new());
        ui.set_invite(SharedString::new());
        self.rooms_key.clear();
        self.refresh_rooms(ui, true); // a lista aberta não pode ficar com a sala antiga
        self.update_monitor(ui);
    }

    /// (Re)cria a thread de atalhos conforme a sala e a configuração.
    fn restart_listener(&mut self) {
        self.listener = None;
        audio::PTT_DOWN.store(false, Ordering::Relaxed);
        if self.client.is_none() {
            return;
        }
        let generation = self.generation;
        self.listener = keys::Listener::start(
            &self.cfg.binds,
            |down| audio::PTT_DOWN.store(down, Ordering::Relaxed),
            move |action| {
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|app, ui| {
                        if app.generation == generation && app.capturing.is_none() {
                            run_action(app, ui, action);
                        }
                    });
                });
            },
        );
    }

    fn apply_voice(&self, ui: &AppWindow) {
        audio::PTT_MODE.store(self.cfg.ptt, Ordering::Relaxed);
        audio::set_threshold(self.cfg.threshold);
        ui.set_ptt_mode(self.cfg.ptt);
        ui.set_threshold(self.cfg.threshold);
    }

    fn refresh_binds(&self, ui: &AppWindow) {
        let rows: Vec<BindItem> = keys::ACTIONS
            .iter()
            .zip(&self.cfg.binds)
            .enumerate()
            .map(|(i, ((_, label), key))| BindItem {
                label: (*label).into(),
                key: key.as_str().into(),
                capturing: self.capturing == Some(i),
            })
            .collect();
        ui.set_binds(ModelRc::new(VecModel::from(rows)));
    }

    /// O medidor só liga o microfone quando está visível e não há chamada (que já o mede).
    fn update_monitor(&mut self, ui: &AppWindow) {
        let visible = self.focused && ui.get_page() == "config";
        if visible && self.client.is_none() && !ui.get_busy() {
            if self.monitor.is_none() {
                self.monitor = Some(audio::Monitor::start(self.cfg.mic.clone()));
            }
        } else {
            self.monitor = None;
        }
        if visible {
            self.meter_timer.restart();
        } else {
            self.meter_timer.stop();
        }
    }

    fn end_capture(&mut self, ui: &AppWindow) {
        self.capturing = None;
        self.capture = keys::Capture::default();
        self.refresh_binds(ui);
    }

    fn row_of(&self, slot: i32) -> Option<(usize, PeerItem)> {
        let i = self.peers.iter().position(|p| p.slot == slot)?;
        Some((i, self.peers.row_data(i)?))
    }

    /// Aplica o volume/mudo salvos para alguém que acabou de entrar.
    fn restore_person(&self, item: &mut PeerItem) {
        let pref = self.cfg.people.get(item.name.as_str()).copied();
        item.volume = pref.map_or(1.0, |p| p.volume.clamp(0.0, 2.0));
        item.local_muted = pref.is_some_and(|p| p.muted);
        if let Some(c) = &self.client {
            c.set_gain(item.slot as u16, if item.local_muted { 0.0 } else { item.volume });
        }
    }

    /// Muda volume/mudo de alguém só para você; `save` grava no disco.
    fn set_person(&mut self, slot: i32, volume: Option<f32>, muted: Option<bool>, save: bool) {
        let Some((i, mut it)) = self.row_of(slot) else { return };
        if it.me {
            return;
        }
        it.volume = volume.unwrap_or(it.volume).clamp(0.0, 2.0);
        it.local_muted = muted.unwrap_or(it.local_muted);
        if let Some(c) = &self.client {
            c.set_gain(slot as u16, if it.local_muted { 0.0 } else { it.volume });
        }
        let pref = config::Person { volume: it.volume, muted: it.local_muted };
        if pref.muted || (pref.volume - 1.0).abs() > 0.01 {
            self.cfg.people.insert(it.name.to_string(), pref);
        } else {
            self.cfg.people.remove(it.name.as_str());
        }
        self.peers.set_row_data(i, it);
        if save {
            self.cfg.save();
        }
    }

    /// Redimensiona as imagens depois que a janela muda de tamanho.
    fn rescale_images(&mut self, ui: &AppWindow) {
        if !update_image_sizes(ui) {
            return;
        }
        let me = self.my_item();
        ui.set_me(me.clone());
        for i in 0..self.peers.row_count() {
            let Some(mut row) = self.peers.row_data(i) else { continue };
            if row.me {
                row.avatar = me.avatar.clone();
                row.avatar_hover = me.avatar_hover.clone();
                row.banner = me.banner.clone();
            } else if let Some(p) = self.profiles.get(&(row.slot as u16)) {
                row.avatar = avatar_fit(&p.avatar).map(Image::from_rgb8).unwrap_or_default();
                row.avatar_hover = avatar_hover_fit(&p.avatar).map(Image::from_rgb8).unwrap_or_default();
                row.banner = banner_fit(&p.banner).map(Image::from_rgb8).unwrap_or_default();
            }
            self.peers.set_row_data(i, row);
        }
    }
}

fn run_action(app: &mut App, ui: &AppWindow, action: keys::Action) {
    use keys::Action::*;
    if app.client.is_none() {
        return;
    }
    match action {
        Mute => app.muted = true,
        Unmute => {
            app.muted = false;
            app.deaf = false;
        }
        ToggleMute => {
            if app.deaf {
                app.deaf = false; // sair do ensurdecido também reativa o microfone
                app.muted = false;
            } else {
                app.muted = !app.muted;
            }
        }
        ToggleDeaf => app.deaf = !app.deaf,
        Ptt => return,
    }
    apply_state(app, ui);
}

/// Teclas vindas da janela: gravação de atalho e atalhos com o app em foco.
fn on_key(app: &mut App, ui: &AppWindow, code: KeyCode, down: bool) {
    let Some(i) = app.capturing else { return };
    if code == KeyCode::Escape {
        app.end_capture(ui);
        return;
    }
    if let Some(bind) = app.capture.event(code, down) {
        let text = bind.format();
        // uma combinação faz uma coisa só: tira de quem já a usava
        for b in app.cfg.binds.iter_mut() {
            if *b == text {
                b.clear();
            }
        }
        app.cfg.binds[i] = text;
        app.cfg.save();
        app.end_capture(ui);
        app.restart_listener();
    }
}

fn join_addr(app: &mut App, ui: &AppWindow, addr: SocketAddr) {
    app.generation += 1;
    let generation = app.generation;
    let profile = app.profile();
    let audio = app.audio_cfg();
    ui.set_busy(true);
    ui.set_status(format!("Conectando em {addr}…").into());

    let my_slot = app.my_slot.clone();
    let cb: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(move |e: Event| {
        let data = match &e {
            Event::Joined(p) => Some(peer_data(p)),
            // o eco do meu próprio perfil é ignorado: já atualizei localmente
            Event::Updated(p) if p.slot != my_slot.load(Ordering::Relaxed) => Some(peer_data(p)),
            _ => None,
        };
        let _ = slint::invoke_from_event_loop(move || handle_event(generation, e, data));
    });

    std::thread::spawn(move || {
        let res = Client::connect(addr, profile, audio, cb);
        let _ = slint::invoke_from_event_loop(move || finish_join(generation, res));
    });
}

fn finish_join(generation: u64, res: Result<(Client, client::Welcome), String>) {
    with_app(|app, ui| {
        if app.generation != generation {
            if let Ok((c, _)) = res {
                c.leave();
            }
            return;
        }
        ui.set_busy(false);
        match res {
            Err(e) => {
                toast(ui, &e);
                ui.set_status(e.into());
                app.leave_room(ui);
            }
            Ok((client, w)) => {
                let me_slot = w.slot;
                app.my_slot.store(me_slot, Ordering::Relaxed);
                app.client = Some(client);
                // reaproveita as imagens já decodificadas da prévia do perfil
                let mut me = ui.get_me();
                me.slot = me_slot as i32;
                me.me = true;
                me.muted = false;
                me.deaf = false;
                me.speaking = false;
                let mut items = vec![me];
                for p in &w.peers {
                    let mut item = to_item(peer_data(p), false, false);
                    app.restore_person(&mut item);
                    items.push(item);
                }
                app.profiles = w.peers.into_iter().map(|p| (p.slot, p.profile)).collect();
                app.peers.set_vec(items);
                ui.set_room_title(w.room.into());
                ui.set_notice(w.audio_notes.join(" ").into());
                ui.set_in_call(true);
                ui.set_hosting(app.host.is_some());
                ui.set_page("call".into());
                sounds::play(Sound::Join, &app.cfg.speaker);
                if app.focused {
                    app.speak_timer.restart();
                }
                app.restart_listener();
                app.update_monitor(ui); // a chamada passa a alimentar o medidor
                if app.cfg.ptt && keys::Bind::parse(&app.cfg.binds[0]).is_none() {
                    ui.set_notice("Modo pressionar para falar sem tecla definida: escolha uma em Config.".into());
                }
                let n = app.peers.row_count() as u16;
                if let Some(d) = &app.discovery {
                    d.update_users(n);
                }
            }
        }
    });
}

fn handle_event(generation: u64, e: Event, data: Option<PeerData>) {
    with_app(|app, ui| {
        if app.generation != generation || app.client.is_none() {
            return;
        }
        let my_slot = app.client.as_ref().map(|c| c.slot);
        if let Event::Joined(p) | Event::Updated(p) = &e {
            if Some(p.slot) != my_slot {
                app.profiles.insert(p.slot, p.profile.clone());
            }
        }
        match e {
            Event::Joined(_) => {
                if let Some(d) = data {
                    let exists = app.peers.iter().any(|p| p.slot == d.slot as i32);
                    if !exists {
                        let mut item = to_item(d, false, false);
                        app.restore_person(&mut item);
                        app.peers.push(item);
                        sounds::play(Sound::Join, &app.cfg.speaker);
                    }
                }
            }
            Event::Updated(_) => {
                if let Some(d) = data {
                    if Some(d.slot) == my_slot {
                        return;
                    }
                    if let Some(i) = app.peers.iter().position(|p| p.slot == d.slot as i32) {
                        let old = app.peers.row_data(i).unwrap();
                        let mut item = to_item(d, false, old.speaking);
                        item.volume = old.volume;
                        item.local_muted = old.local_muted;
                        app.peers.set_row_data(i, item);
                    }
                }
            }
            Event::Left(slot) => {
                app.profiles.remove(&slot);
                if ui.get_menu_slot() == slot as i32 {
                    ui.set_menu_open(false);
                }
                if let Some(i) = app.peers.iter().position(|p| p.slot == slot as i32) {
                    app.peers.remove(i);
                    sounds::play(Sound::Leave, &app.cfg.speaker);
                }
            }
            Event::Closed(msg) => {
                app.leave_room(ui);
                ui.set_status(msg.clone().into());
                toast(ui, &msg);
                return;
            }
        }
        let n = app.peers.row_count() as u16;
        if let Some(d) = &app.discovery {
            d.update_users(n);
        }
    });
}

fn pick_image(kind: &'static str) {
    std::thread::spawn(move || {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Imagens", &["png", "jpg", "jpeg", "webp"])
            .set_title(if kind == "avatar" { "Escolher foto" } else { "Escolher banner" })
            .pick_file()
        else {
            return;
        };
        let res = img::load_for_crop(&path);
        let _ = slint::invoke_from_event_loop(move || {
            with_app(|app, ui| match res {
                Ok(src) => {
                    app.pending_crop = Some((kind, src.full));
                    ui.set_crop_title(if kind == "avatar" { "Cortar foto" } else { "Cortar banner" }.into());
                    ui.set_crop_aspect(if kind == "avatar" { 1.0 } else { 12.0 });
                    ui.set_crop_image(Image::from_rgb8(src.preview));
                    ui.set_crop_zoom(1.0);
                    ui.set_crop_pan_x(0.0);
                    ui.set_crop_pan_y(0.0);
                    ui.set_crop_open(true);
                }
                Err(e) => toast(ui, &e),
            });
        });
    });
}

fn close_crop(app: &mut App, ui: &AppWindow) {
    app.pending_crop = None;
    ui.set_crop_open(false);
    ui.set_crop_image(Image::default()); // libera a prévia
}

fn set_image(app: &mut App, ui: &AppWindow, kind: &str, bytes: Vec<u8>) {
    config::save_image(kind, &bytes);
    if kind == "avatar" {
        app.avatar = bytes;
    } else {
        app.banner = bytes;
    }
    app.refresh_me(ui);
    toast(ui, "Perfil atualizado.");
}

/// Indicador de fala: só lê uma máscara atômica e mexe nas linhas que mudaram.
fn tick_speaking(app: &mut App) {
    let Some(c) = &app.client else { return };
    let mask = c.speaking_mask();
    if mask == app.last_mask {
        return;
    }
    let changed = mask ^ app.last_mask;
    app.last_mask = mask;
    for i in 0..app.peers.row_count() {
        let Some(mut it) = app.peers.row_data(i) else { continue };
        let bit = 1u32 << (it.slot as u32 & 31);
        if changed & bit != 0 {
            it.speaking = mask & bit != 0;
            app.peers.set_row_data(i, it);
        }
    }
}

fn set_focus(app: &mut App, ui: &AppWindow, focused: bool) {
    if app.focused == focused {
        return;
    }
    app.focused = focused;
    if !focused {
        keys::window_keys_clear();
        if app.capturing.is_some() {
            app.end_capture(ui);
        }
    }
    app.update_monitor(ui);
    if focused {
        if app.client.is_some() {
            app.speak_timer.restart();
            tick_speaking(app);
        }
        app.refresh_rooms(ui, false);
    } else {
        // sem foco: nada de timer; apaga os destaques para não ficarem congelados
        app.speak_timer.stop();
        app.last_mask = 0;
        for i in 0..app.peers.row_count() {
            if let Some(mut it) = app.peers.row_data(i) {
                if it.speaking {
                    it.speaking = false;
                    app.peers.set_row_data(i, it);
                }
            }
        }
    }
}

fn apply_state(app: &mut App, ui: &AppWindow) {
    ui.set_muted(app.muted);
    ui.set_deaf(app.deaf);
    if let Some(c) = &app.client {
        let (was_muted, was_deaf) = app.sounded;
        let silent = app.muted || app.deaf;
        if app.deaf && !was_deaf {
            sounds::play(Sound::Deafen, &app.cfg.speaker);
        } else if silent != (was_muted || was_deaf) {
            sounds::play(if silent { Sound::Mute } else { Sound::Unmute }, &app.cfg.speaker);
        }
        app.sounded = (app.muted, app.deaf);
        c.set_state(app.muted, app.deaf);
        if let Some(i) = app.peers.iter().position(|p| p.slot == c.slot as i32) {
            let mut it = app.peers.row_data(i).unwrap();
            it.muted = app.muted;
            it.deaf = app.deaf;
            app.peers.set_row_data(i, it);
        }
    }
}

fn cycle(list: &[String], current: &str, dir: i32) -> String {
    // índice 0 = padrão do sistema
    let cur = list.iter().position(|n| n == current).map(|i| i + 1).unwrap_or(0) as i32;
    let n = list.len() as i32 + 1;
    let next = (cur + dir).rem_euclid(n);
    if next == 0 { String::new() } else { list[next as usize - 1].clone() }
}


/// Pré-visualização com pessoas fictícias (cargo build --features demo; WR_DEMO=1).
#[cfg(feature = "demo")]
fn demo(app: &mut App, ui: &AppWindow) {
    fn synth(w: u32, h: u32, seed: u32, stripes: bool) -> Buf {
        let mut b = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
        let px = b.make_mut_slice();
        for y in 0..h {
            for x in 0..w {
                let t = x as f32 / w as f32;
                let s = seed as f32;
                let mut r = 40.0 + 200.0 * ((t * 3.0 + s).sin() * 0.5 + 0.5);
                let mut g = 60.0 + 150.0 * ((t * 2.0 + s * 1.7).cos() * 0.5 + 0.5);
                let mut bl = 120.0 + 120.0 * (((y as f32 / h as f32) + s).sin() * 0.5 + 0.5);
                if stripes && ((x + y * 2) / 18) % 2 == 0 {
                    r *= 0.85; g *= 0.85; bl *= 0.85;
                }
                px[(y * w + x) as usize] = Rgb8Pixel { r: r as u8, g: g as u8, b: bl as u8 };
            }
        }
        b
    }
    let people = [
        (1u16, "Você (demo)", true, false, true, false, false),
        (2, "Marina", true, true, false, true, false),
        (3, "Pedro Henrique", false, true, false, false, false),
        (4, "Luiza", true, false, false, false, true),
        (5, "Kaique", false, false, false, false, false),
    ];
    let items: Vec<PeerItem> = people
        .iter()
        .enumerate()
        .map(|(i, (slot, name, av, bn, speaking, muted, deaf))| {
            to_item(
                PeerData {
                    slot: *slot,
                    name: name.to_string(),
                    avatar: av.then(|| synth(40, 40, i as u32 + 1, false)),
                    avatar_hover: av.then(|| synth(44, 44, i as u32 + 1, false)),
                    color: [0x4BE3A8, 0x5AA7FF, 0xFFD166, 0xFF6FAE, 0x4BE3A8][i],
                    banner: bn.then(|| synth(878, 60, i as u32 * 2 + 1, true)),
                    muted: *muted,
                    deaf: *deaf,
                },
                i == 0,
                *speaking,
            )
        })
        .collect();
    ui.set_me(items[0].clone());
    app.peers.set_vec(items);
    ui.set_room_title("Sala da galera".into());
    ui.set_in_call(true);
    ui.set_hosting(true);
    ui.set_invite("100.64.0.7:45873    192.168.0.12:45873".into());
    ui.set_muted(false);
    ui.set_notice("".into());
    let v = vec![
        RoomItem { name: "Sala da galera".into(), host: "Marina".into(), addr: "100.64.0.9:45873".into(), users: 3, max: 16, via: "VPN".into() },
        RoomItem { name: "Estudo".into(), host: "Pedro".into(), addr: "192.168.0.40:45873".into(), users: 1, max: 16, via: "LAN".into() },
    ];
    ui.set_rooms(ModelRc::new(VecModel::from(v)));
    ui.set_status("2 salas encontradas".into());
    ui.set_vpn_peers(ModelRc::new(VecModel::from(vec![SharedString::from("100.64.0.9"), SharedString::from("10.8.0.0/24")])));
    let pg = std::env::var("WR_DEMO_PAGE").unwrap_or_else(|_| "call".into());
    if let Some(kind) = pg.strip_prefix("crop-") {
        ui.set_crop_title(if kind == "avatar" { "Cortar foto" } else { "Cortar banner" }.into());
        ui.set_crop_aspect(if kind == "avatar" { 1.0 } else { 12.0 });
        ui.set_crop_image(Image::from_rgb8(synth(900, 600, 3, false)));
        ui.set_crop_zoom(1.6);
        ui.set_crop_pan_x(40.0);
        ui.set_crop_open(true);
        ui.set_page("profile".into());
    } else if pg == "config" {
        app.cfg.binds = ["Ctrl".into(), String::new(), String::new(), "Ctrl+Shift+M".into(), "F9".into()];
        app.refresh_binds(ui);
        ui.set_mic_level(0.55);
        ui.set_page("config".into());
    } else {
        ui.set_page(pg.into());
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // glibc: poucas arenas e imagens grandes via mmap (devolvidas ao SO ao liberar) = menos RAM residente
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 256 * 1024);
    }

    let ui = AppWindow::new()?;
    let cfg = Config::load();
    let discovery = match Discovery::start() {
        Ok(d) => Some(d),
        Err(e) => {
            eprintln!("Descoberta indisponível: {e}");
            ui.set_status(format!("Busca automática indisponível ({e}). Use convite/IP.").into());
            None
        }
    };

    let peers = Rc::new(VecModel::<PeerItem>::default());
    ui.set_peers(ModelRc::from(peers.clone()));
    ui.set_new_room_name(cfg.room_name.clone().into());

    let speak_timer = slint::Timer::default();
    speak_timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), || {
        with_app(|app, _| tick_speaking(app));
    });
    speak_timer.stop(); // só roda dentro de uma sala e com a janela em foco

    let meter_timer = slint::Timer::default();
    meter_timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), || {
        with_app(|_, ui| ui.set_mic_level(audio::mic_level()));
    });
    meter_timer.stop();

    update_image_sizes(&ui);

    let mut app = App {
        ui: ui.as_weak(),
        avatar: config::load_image("avatar"),
        banner: config::load_image("banner"),
        cfg,
        discovery,
        host: None,
        client: None,
        generation: 0,
        muted: false,
        deaf: false,
        peers,
        hosted_id: None,
        mics: vec![],
        speakers: vec![],
        rooms_key: String::new(),
        focused: true,
        last_mask: 0,
        speak_timer,
        pending_crop: None,
        my_slot: Arc::new(AtomicU16::new(0)),
        profiles: HashMap::new(),
        resize_timer: slint::Timer::default(),
        listener: None,
        capturing: None,
        capture: Default::default(),
        monitor: None,
        meter_timer,
        sounded: (false, false),
        closing: None,
    };
    app.apply_voice(&ui);
    app.refresh_binds(&ui);
    apply_theme(&ui, app.cfg.theme);
    ui.set_speak_color(rgb(app.cfg.speak));
    ui.set_denoise(app.cfg.denoise);
    audio::DENOISE.store(app.cfg.denoise, Ordering::Relaxed);
    app.set_targets();
    app.refresh_me(&ui);
    app.refresh_ifaces(&ui);
    app.refresh_devices(&ui);
    if let Some(d) = &app.discovery {
        d.scan(true);
    }
    #[cfg(feature = "demo")]
    if std::env::var("WR_DEMO").is_ok() {
        demo(&mut app, &ui);
    }
    APP.with(|a| *a.borrow_mut() = Some(app));

    // ── callbacks ──
    ui.on_page_changed(|page| {
        with_app(|app, ui| {
            if app.capturing.is_some() {
                app.end_capture(ui);
            }
            match page.as_str() {
            "rooms" => {
                if let Some(d) = &app.discovery {
                    d.scan(true);
                }
                app.refresh_rooms(ui, true);
            }
            "net" => app.refresh_ifaces(ui),
            "config" => app.refresh_devices(ui),
            _ => {}
            }
            app.update_monitor(ui);
        });
    });

    ui.on_set_denoise(|on| {
        with_app(|app, ui| {
            app.cfg.denoise = on;
            app.cfg.save();
            audio::DENOISE.store(on, Ordering::Relaxed);
            ui.set_denoise(on);
        });
    });
    ui.on_pick_color(|target, color| {
        with_app(|app, ui| {
            let v = (color.red() as u32) << 16 | (color.green() as u32) << 8 | color.blue() as u32;
            if target == "theme" {
                app.cfg.theme = v;
                apply_theme(ui, v);
            } else {
                app.cfg.speak = v;
                ui.set_speak_color(rgb(v));
                app.refresh_me(ui);
            }
            app.cfg.save();
        });
    });
    // abre o seletor próprio já posicionado na cor atual
    ui.on_open_picker(|target| {
        with_app(|app, ui| {
            let c = if target == "theme" { app.cfg.theme } else { app.cfg.speak };
            let hsva = rgb(c).to_hsva();
            ui.set_picker_target(target);
            ui.set_picker_h(hsva.hue);
            ui.set_picker_s(hsva.saturation);
            ui.set_picker_v(hsva.value);
            ui.set_picker_open(true);
        });
    });
    ui.on_open_menu(|slot| {
        with_app(|app, ui| {
            let Some((_, it)) = app.row_of(slot) else { return };
            if it.me {
                return;
            }
            ui.set_menu_slot(slot);
            ui.set_menu_name(it.name);
            ui.set_menu_volume(it.volume);
            ui.set_menu_muted(it.local_muted);
            ui.set_menu_open(true);
        });
    });
    ui.on_set_volume(|slot, v, done| {
        with_app(|app, ui| {
            let v = v.clamp(0.0, 2.0);
            let v = if (v - 1.0).abs() < 0.05 { 1.0 } else { v }; // "gruda" em 100 %
            ui.set_menu_volume(v);
            app.set_person(slot, Some(v), None, done);
        });
    });
    ui.on_set_local_mute(|slot, muted| {
        with_app(|app, ui| {
            ui.set_menu_muted(muted);
            app.set_person(slot, None, Some(muted), true);
        });
    });
    ui.on_set_ptt(|ptt| {
        with_app(|app, ui| {
            app.cfg.ptt = ptt;
            app.cfg.save();
            app.apply_voice(ui);
        });
    });
    // o slider chama a cada movimento: aplica na hora e salva ao soltar
    ui.on_set_threshold(|v, done| {
        with_app(|app, ui| {
            app.cfg.threshold = v.clamp(0.0, 1.0);
            app.apply_voice(ui);
            if done {
                app.cfg.save();
            }
        });
    });
    ui.on_capture_bind(|i| {
        with_app(|app, ui| {
            app.capture = Default::default();
            app.capturing = (i >= 0 && (i as usize) < keys::ACTIONS.len()).then_some(i as usize);
            app.refresh_binds(ui);
        });
    });
    ui.on_clear_bind(|i| {
        with_app(|app, ui| {
            if let Some(b) = app.cfg.binds.get_mut(i as usize) {
                b.clear();
                app.cfg.save();
                app.end_capture(ui);
                app.restart_listener();
            }
        });
    });

    ui.on_scan(|sweep| {
        with_app(|app, ui| {
            if let Some(d) = &app.discovery {
                d.scan(sweep);
                ui.set_status("Buscando salas na rede e nas VPNs…".into());
            } else {
                toast(ui, "A busca automática não está disponível. Use convite/IP.");
            }
        });
    });

    ui.on_create_room(|name| {
        with_app(|app, ui| {
            if ui.get_busy() {
                return;
            }
            let name = name.trim().to_string();
            let name = if name.is_empty() { "Sala sem nome".to_string() } else { name };
            if app.client.is_some() || app.host.is_some() {
                app.leave_room(ui);
            }
            app.cfg.room_name = name.clone();
            app.cfg.save();
            let host = match Host::start(name.clone(), app.cfg.port) {
                Ok(h) => h,
                Err(e) => {
                    toast(ui, &format!("Não foi possível criar a sala: {e}"));
                    return;
                }
            };
            let port = host.port;
            let ad = RoomAd {
                id: host.room_id,
                name,
                host: app.cfg.name.clone(),
                port,
                users: 0,
                max: MAX_PEERS as u16,
            };
            app.hosted_id = Some(ad.id);
            if let Some(d) = &app.discovery {
                d.set_hosted(Some(ad));
            }
            let mut ifs = discovery::interfaces();
            ifs.sort_by_key(|i| !i.vpn);
            let invite = ifs.iter().map(|i| format!("{}:{}", i.ip, port)).collect::<Vec<_>>().join("    ");
            ui.set_invite(if invite.is_empty() { format!("127.0.0.1:{port}") } else { invite }.into());
            app.host = Some(host);
            join_addr(app, ui, SocketAddr::from(([127, 0, 0, 1], port)));
        });
    });

    ui.on_join(|text| {
        with_app(|app, ui| {
            if ui.get_busy() {
                return;
            }
            let Some(addr) = discovery::parse_invite(&text) else {
                toast(ui, "Convite inválido. Use IP ou IP:porta.");
                return;
            };
            if app.client.is_some() || app.host.is_some() {
                app.leave_room(ui);
            }
            join_addr(app, ui, addr);
        });
    });

    ui.on_leave(|| {
        with_app(|app, ui| {
            app.leave_room(ui);
            ui.set_page("rooms".into());
            if let Some(d) = &app.discovery {
                d.scan(false);
            }
        });
    });

    ui.on_toggle_mute(|| {
        with_app(|app, ui| {
            if app.deaf {
                app.deaf = false; // sair do ensurdecido também reativa o microfone
                app.muted = false;
            } else {
                app.muted = !app.muted;
            }
            apply_state(app, ui);
        });
    });

    ui.on_toggle_deaf(|| {
        with_app(|app, ui| {
            app.deaf = !app.deaf;
            apply_state(app, ui);
        });
    });

    ui.on_pick_avatar(|| pick_image("avatar"));
    ui.on_pick_banner(|| pick_image("banner"));
    ui.on_crop_cancel(|| {
        with_app(close_crop);
    });
    ui.on_crop_confirm(|fx, fy, fw, fh| {
        with_app(|app, ui| {
            let Some((kind, src)) = app.pending_crop.take() else { return };
            ui.set_crop_open(false);
            ui.set_crop_image(Image::default());
            let size = if kind == "avatar" { img::AVATAR } else { img::BANNER };
            std::thread::spawn(move || {
                let res = img::crop_encode(&src, (fx, fy, fw, fh), size);
                drop(src);
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|app, ui| match res {
                        Ok(bytes) => set_image(app, ui, kind, bytes),
                        Err(e) => toast(ui, &e),
                    });
                });
            });
        });
    });
    ui.on_clear_avatar(|| {
        with_app(|app, ui| set_image(app, ui, "avatar", vec![]));
    });
    ui.on_clear_banner(|| {
        with_app(|app, ui| set_image(app, ui, "banner", vec![]));
    });

    ui.on_save_name(|name| {
        with_app(|app, ui| {
            let name: String = name.trim().chars().take(proto::MAX_NAME).collect();
            if name.is_empty() {
                toast(ui, "O nome não pode ficar vazio.");
                return;
            }
            app.cfg.name = name;
            app.cfg.save();
            app.refresh_me(ui);
            toast(ui, "Perfil salvo.");
        });
    });

    ui.on_add_peer(|text| {
        with_app(|app, ui| {
            let t = text.trim().to_string();
            if t.is_empty() {
                return;
            }
            if discovery::expand_target(&t, true).is_empty() {
                toast(ui, "Endereço inválido. Exemplos: 10.8.0.5 ou 10.8.0.0/24");
                return;
            }
            if !app.cfg.peers.contains(&t) {
                app.cfg.peers.push(t);
                app.cfg.save();
                app.set_targets();
            }
            ui.set_peer_input(SharedString::new());
            app.refresh_ifaces(ui);
            if let Some(d) = &app.discovery {
                d.scan(true);
            }
        });
    });

    ui.on_remove_peer(|i| {
        with_app(|app, ui| {
            if (i as usize) < app.cfg.peers.len() {
                app.cfg.peers.remove(i as usize);
                app.cfg.save();
                app.set_targets();
                app.refresh_ifaces(ui);
            }
        });
    });

    ui.on_cycle_mic(|dir| {
        with_app(|app, ui| {
            app.cfg.mic = cycle(&app.mics, &app.cfg.mic, dir);
            app.cfg.save();
            app.refresh_devices(ui);
            app.monitor = None; // reabre com o microfone novo
            app.update_monitor(ui);
        });
    });
    ui.on_cycle_speaker(|dir| {
        with_app(|app, ui| {
            app.cfg.speaker = cycle(&app.speakers, &app.cfg.speaker, dir);
            app.cfg.save();
            app.refresh_devices(ui);
        });
    });

    ui.window().on_close_requested(|| {
        with_app(|app, ui| app.leave_room(ui));
        slint::CloseRequestResponse::HideWindow
    });

    // ── timers ──
    // lista de salas: atualiza sozinha enquanto a aba está aberta; reconsulta a cada 6 s
    let tick = std::cell::Cell::new(0u32);
    let rooms_timer = slint::Timer::default();
    rooms_timer.start(slint::TimerMode::Repeated, Duration::from_millis(1000), move || {
        tick.set(tick.get().wrapping_add(1));
        let t = tick.get();
        with_app(|app, ui| {
            if app.focused && ui.get_page() == "rooms" {
                if t % 6 == 0 {
                    if let Some(d) = &app.discovery {
                        d.scan(false);
                    }
                }
                app.refresh_rooms(ui, false);
            }
        });
    });

    // eventos da janela: foco, teclado e tamanho
    ui.window().on_winit_window_event(|_, ev| {
        use winit::event::WindowEvent;
        match ev {
            WindowEvent::Focused(f) => {
                let f = *f;
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|app, ui| set_focus(app, ui, f));
                });
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    let down = event.state.is_pressed();
                    keys::window_key(code, down);
                    let capturing = with_app(|app, ui| {
                        let c = app.capturing.is_some();
                        if c && !event.repeat {
                            on_key(app, ui, code, down);
                        }
                        c
                    });
                    if capturing == Some(true) {
                        return EventResult::PreventDefault;
                    }
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                // espera a janela parar de mudar antes de redimensionar as imagens
                let _ = slint::invoke_from_event_loop(|| {
                    with_app(|app, _| {
                        app.resize_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(200), || {
                            with_app(|app, ui| app.rescale_images(ui));
                        });
                    });
                });
            }
            _ => {}
        }
        EventResult::Propagate
    });

    // o tamanho real (e o fator de escala) só é conhecido depois que a janela aparece
    slint::Timer::single_shot(Duration::from_millis(300), || {
        with_app(|app, ui| app.rescale_images(ui));
    });

    sounds::init();
    ui.run()?;
    // dá tempo de avisar a sala antes de o processo acabar
    if let Some(t) = with_app(|app, _| app.closing.take()).flatten() {
        let _ = t.join();
    }
    Ok(())
}
