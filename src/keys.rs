//! Atalhos de teclado, inclusive com a janela sem foco (para falar durante um jogo).
//!
//! Uma thread leve consulta o teclado a cada 20 ms, só enquanto você está numa sala e há
//! algum atalho definido. Windows: `GetAsyncKeyState`. Linux: X11 `XQueryKeymap`
//! (no Wayland o sistema só mostra as teclas quando a janela do app está em foco).
//! Os eventos da própria janela também contam, então em foco funciona em qualquer lugar.

use slint::winit_030::winit::keyboard::KeyCode;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ptt,
    Mute,
    Unmute,
    ToggleMute,
    ToggleDeaf,
}

/// A ordem é a mesma de `Config::binds` e da lista na interface.
pub const ACTIONS: [(Action, &str); 5] = [
    (Action::Ptt, "Pressionar para falar"),
    (Action::Mute, "Mutar"),
    (Action::Unmute, "Desmutar"),
    (Action::ToggleMute, "Alternar mudo"),
    (Action::ToggleDeaf, "Alternar surdo"),
];

struct Key {
    name: &'static str,
    code: KeyCode,
    /// virtual-key do Windows
    #[cfg_attr(not(windows), allow(dead_code))]
    vk: u16,
    /// keysym do X11
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    sym: u32,
}

macro_rules! keys {
    ($($name:literal, $code:ident, $vk:expr, $sym:expr;)*) => {
        const KEYS: &[Key] = &[$(Key { name: $name, code: KeyCode::$code, vk: $vk, sym: $sym }),*];
    };
}

keys! {
    // modificadores primeiro (índices 0..8)
    "Ctrl", ControlLeft, 0xA2, 0xffe3;
    "Ctrl direito", ControlRight, 0xA3, 0xffe4;
    "Shift", ShiftLeft, 0xA0, 0xffe1;
    "Shift direito", ShiftRight, 0xA1, 0xffe2;
    "Alt", AltLeft, 0xA4, 0xffe9;
    "AltGr", AltRight, 0xA5, 0xfe03;
    "Win", SuperLeft, 0x5B, 0xffeb;
    "Win direito", SuperRight, 0x5C, 0xffec;
    "A", KeyA, 0x41, 0x61; "B", KeyB, 0x42, 0x62; "C", KeyC, 0x43, 0x63; "D", KeyD, 0x44, 0x64;
    "E", KeyE, 0x45, 0x65; "F", KeyF, 0x46, 0x66; "G", KeyG, 0x47, 0x67; "H", KeyH, 0x48, 0x68;
    "I", KeyI, 0x49, 0x69; "J", KeyJ, 0x4A, 0x6a; "K", KeyK, 0x4B, 0x6b; "L", KeyL, 0x4C, 0x6c;
    "M", KeyM, 0x4D, 0x6d; "N", KeyN, 0x4E, 0x6e; "O", KeyO, 0x4F, 0x6f; "P", KeyP, 0x50, 0x70;
    "Q", KeyQ, 0x51, 0x71; "R", KeyR, 0x52, 0x72; "S", KeyS, 0x53, 0x73; "T", KeyT, 0x54, 0x74;
    "U", KeyU, 0x55, 0x75; "V", KeyV, 0x56, 0x76; "W", KeyW, 0x57, 0x77; "X", KeyX, 0x58, 0x78;
    "Y", KeyY, 0x59, 0x79; "Z", KeyZ, 0x5A, 0x7a;
    "0", Digit0, 0x30, 0x30; "1", Digit1, 0x31, 0x31; "2", Digit2, 0x32, 0x32; "3", Digit3, 0x33, 0x33;
    "4", Digit4, 0x34, 0x34; "5", Digit5, 0x35, 0x35; "6", Digit6, 0x36, 0x36; "7", Digit7, 0x37, 0x37;
    "8", Digit8, 0x38, 0x38; "9", Digit9, 0x39, 0x39;
    "F1", F1, 0x70, 0xffbe; "F2", F2, 0x71, 0xffbf; "F3", F3, 0x72, 0xffc0; "F4", F4, 0x73, 0xffc1;
    "F5", F5, 0x74, 0xffc2; "F6", F6, 0x75, 0xffc3; "F7", F7, 0x76, 0xffc4; "F8", F8, 0x77, 0xffc5;
    "F9", F9, 0x78, 0xffc6; "F10", F10, 0x79, 0xffc7; "F11", F11, 0x7A, 0xffc8; "F12", F12, 0x7B, 0xffc9;
    "Num 0", Numpad0, 0x60, 0xff9e; "Num 1", Numpad1, 0x61, 0xff9c; "Num 2", Numpad2, 0x62, 0xff99;
    "Num 3", Numpad3, 0x63, 0xff9b; "Num 4", Numpad4, 0x64, 0xff96; "Num 5", Numpad5, 0x65, 0xff9d;
    "Num 6", Numpad6, 0x66, 0xff98; "Num 7", Numpad7, 0x67, 0xff95; "Num 8", Numpad8, 0x68, 0xff97;
    "Num 9", Numpad9, 0x69, 0xff9a;
    "Num *", NumpadMultiply, 0x6A, 0xffaa; "Num +", NumpadAdd, 0x6B, 0xffab;
    "Num -", NumpadSubtract, 0x6D, 0xffad; "Num /", NumpadDivide, 0x6F, 0xffaf;
    "Espaço", Space, 0x20, 0x20;
    "Tab", Tab, 0x09, 0xff09;
    "CapsLock", CapsLock, 0x14, 0xffe5;
    "Insert", Insert, 0x2D, 0xff63;
    "Delete", Delete, 0x2E, 0xffff;
    "Home", Home, 0x24, 0xff50;
    "End", End, 0x23, 0xff57;
    "PageUp", PageUp, 0x21, 0xff55;
    "PageDown", PageDown, 0x22, 0xff56;
    "Seta esquerda", ArrowLeft, 0x25, 0xff51;
    "Seta cima", ArrowUp, 0x26, 0xff52;
    "Seta direita", ArrowRight, 0x27, 0xff53;
    "Seta baixo", ArrowDown, 0x28, 0xff54;
    "ScrollLock", ScrollLock, 0x91, 0xff14;
    "Pause", Pause, 0x13, 0xff13;
}

const N: usize = 128;
const _: () = assert!(KEYS.len() <= N);

/// Teclas seguradas segundo os eventos da própria janela.
static WINDOW_DOWN: [AtomicBool; N] = [const { AtomicBool::new(false) }; N];

pub fn index_of(code: KeyCode) -> Option<usize> {
    KEYS.iter().position(|k| k.code == code)
}

pub fn window_key(code: KeyCode, down: bool) {
    if let Some(i) = index_of(code) {
        WINDOW_DOWN[i].store(down, Ordering::Relaxed);
    }
}

/// Ao perder o foco não recebemos mais o "soltou": zera tudo.
pub fn window_keys_clear() {
    for k in &WINDOW_DOWN {
        k.store(false, Ordering::Relaxed);
    }
}

// Modificadores como máscara: esquerdo e direito valem o mesmo.
const CTRL: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;
const WIN: u8 = 8;
const MOD_NAMES: [(u8, &str); 4] = [(CTRL, "Ctrl"), (SHIFT, "Shift"), (ALT, "Alt"), (WIN, "Win")];

fn mod_of(i: usize) -> u8 {
    match i {
        0 | 1 => CTRL,
        2 | 3 => SHIFT,
        4 => ALT, // AltGr fica de fora: no teclado ABNT ele é usado para digitar
        6 | 7 => WIN,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bind {
    mods: u8,
    key: usize,
}

impl Bind {
    /// "Ctrl+Shift+M" -> Bind
    pub fn parse(s: &str) -> Option<Bind> {
        let mut rest = s;
        let mut mods = 0;
        for (bit, name) in MOD_NAMES {
            if let Some(r) = rest.strip_prefix(name).and_then(|r| r.strip_prefix('+')) {
                rest = r;
                mods |= bit;
            }
        }
        let key = KEYS.iter().position(|k| k.name == rest)?;
        Some(Bind { mods, key })
    }

    pub fn format(&self) -> String {
        let mut s = String::new();
        for (bit, name) in MOD_NAMES {
            if self.mods & bit != 0 {
                s.push_str(name);
                s.push('+');
            }
        }
        s.push_str(KEYS[self.key].name);
        s
    }

    /// `exact`: os modificadores segurados têm que ser exatamente os do atalho
    /// (para "M" não disparar com Ctrl+M). No pressionar-para-falar basta conter,
    /// assim dá para falar segurando Shift para correr no jogo, por exemplo.
    pub fn is_down(&self, down: &dyn Fn(usize) -> bool, exact: bool) -> bool {
        if !down(self.key) {
            return false;
        }
        let mut held = 0;
        for i in 0..8 {
            if i != self.key && down(i) {
                held |= mod_of(i);
            }
        }
        if exact {
            held == self.mods
        } else {
            held & self.mods == self.mods
        }
    }
}

/// Captura de um atalho novo: tecla comum (com os modificadores) ou um modificador sozinho.
#[derive(Default)]
pub struct Capture {
    held: Vec<usize>,
}

impl Capture {
    /// Devolve o atalho quando a combinação está completa.
    pub fn event(&mut self, code: KeyCode, down: bool) -> Option<Bind> {
        let i = index_of(code)?;
        let is_mod = i < 8;
        if down {
            if is_mod {
                if !self.held.contains(&i) {
                    self.held.push(i);
                }
                return None;
            }
            let mods = self.held.iter().fold(0, |m, &h| m | mod_of(h));
            return Some(Bind { mods, key: i });
        }
        // soltou um modificador sem ter apertado outra tecla: o atalho é ele mesmo
        if is_mod && self.held.contains(&i) {
            let mods = self.held.iter().filter(|&&h| h != i).fold(0, |m, &h| m | mod_of(h));
            return Some(Bind { mods, key: i });
        }
        None
    }
}

// ───────────────────────── leitura global ─────────────────────────

#[cfg(windows)]
mod global {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }

    pub struct Keyboard;

    impl Keyboard {
        pub fn open() -> Option<Keyboard> {
            Some(Keyboard)
        }
        pub fn refresh(&mut self) {}
        pub fn down(&self, i: usize) -> bool {
            unsafe { GetAsyncKeyState(super::KEYS[i].vk as i32) as u16 & 0x8000 != 0 }
        }
    }
}

#[cfg(target_os = "linux")]
mod global {
    use std::os::raw::c_char;
    use x11_dl::xlib::{Display, Xlib};

    pub struct Keyboard {
        x: Xlib,
        dpy: *mut Display,
        codes: Vec<u8>,
        state: [c_char; 32],
    }

    impl Keyboard {
        /// `None` sem servidor X (Wayland puro): aí só valem as teclas com a janela em foco.
        pub fn open() -> Option<Keyboard> {
            let x = Xlib::open().ok()?;
            let dpy = unsafe { (x.XOpenDisplay)(std::ptr::null()) };
            if dpy.is_null() {
                return None;
            }
            let codes = super::KEYS
                .iter()
                .map(|k| unsafe { (x.XKeysymToKeycode)(dpy, k.sym as _) })
                .collect();
            Some(Keyboard { x, dpy, codes, state: [0; 32] })
        }

        pub fn refresh(&mut self) {
            unsafe { (self.x.XQueryKeymap)(self.dpy, self.state.as_mut_ptr()) };
        }

        pub fn down(&self, i: usize) -> bool {
            let c = self.codes[i] as usize;
            c != 0 && (self.state[c / 8] as u8) & (1 << (c % 8)) != 0
        }
    }

    impl Drop for Keyboard {
        fn drop(&mut self) {
            unsafe { (self.x.XCloseDisplay)(self.dpy) };
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod global {
    pub struct Keyboard;
    impl Keyboard {
        pub fn open() -> Option<Keyboard> {
            None
        }
        pub fn refresh(&mut self) {}
        pub fn down(&self, _: usize) -> bool {
            false
        }
    }
}

/// Thread de atalhos; soltar o `Listener` encerra.
pub struct Listener {
    stop: Arc<AtomicBool>,
}

impl Listener {
    /// `ptt` é chamado quando o estado da tecla de falar muda; `action` uma vez por aperto.
    pub fn start(
        binds: &[String; 5],
        ptt: impl Fn(bool) + Send + 'static,
        action: impl Fn(Action) + Send + 'static,
    ) -> Option<Listener> {
        let binds: Vec<(Action, Bind)> = ACTIONS
            .iter()
            .zip(binds)
            .filter_map(|((a, _), s)| Bind::parse(s).map(|b| (*a, b)))
            .collect();
        if binds.is_empty() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        thread::Builder::new()
            .name("keys".into())
            .spawn(move || {
                let mut kb = global::Keyboard::open();
                // começa como "já apertado": uma tecla segurada na entrada não dispara
                let mut was: Vec<bool> = binds.iter().map(|(a, _)| *a != Action::Ptt).collect();
                while !s2.load(Ordering::Relaxed) {
                    if let Some(k) = kb.as_mut() {
                        k.refresh();
                    }
                    let down = |i: usize| {
                        WINDOW_DOWN[i].load(Ordering::Relaxed) || kb.as_ref().is_some_and(|k| k.down(i))
                    };
                    for (n, (a, b)) in binds.iter().enumerate() {
                        let now = b.is_down(&down, *a != Action::Ptt);
                        if now != was[n] {
                            was[n] = now;
                            if *a == Action::Ptt {
                                ptt(now);
                            } else if now {
                                action(*a);
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                ptt(false);
            })
            .ok()?;
        Some(Listener { stop })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_format_and_match() {
        for s in ["M", "Ctrl+Shift+M", "Ctrl", "F9", "Num +", "Shift+Num +"] {
            assert_eq!(Bind::parse(s).unwrap().format(), s);
        }
        assert!(Bind::parse("").is_none());
        let m = Bind::parse("M").unwrap();
        let ctrl_m = |i: usize| i == 0 || KEYS[i].name == "M";
        assert!(!m.is_down(&ctrl_m, true), "M não pode disparar com Ctrl+M");
        assert!(m.is_down(&ctrl_m, false));
        assert!(Bind::parse("Ctrl+M").unwrap().is_down(&ctrl_m, true));
        // modificador sozinho como tecla de falar
        assert!(Bind::parse("Ctrl").unwrap().is_down(&|i| i == 0, true));
    }

    #[test]
    fn capture_combo_and_lone_modifier() {
        let mut c = Capture::default();
        assert!(c.event(KeyCode::ControlLeft, true).is_none());
        assert_eq!(c.event(KeyCode::KeyM, true).unwrap().format(), "Ctrl+M");
        let mut c = Capture::default();
        c.event(KeyCode::ShiftRight, true);
        assert_eq!(c.event(KeyCode::ShiftRight, false).unwrap().format(), "Shift direito");
    }
}
