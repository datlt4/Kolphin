//! Read text aloud: a TTS service (URL + provider in settings) turns it into mp3s, a floating player plays them
//! with seeking and speed. Long text goes in pieces of at most MAX_WORDS words, cut at sentence ends.
use gstreamer as gst;
use gst::prelude::*;
use gtk::{glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

pub const PROVIDERS: &[&str] = &["vifast", "vieneu", "zerotts", "edge", "auto"];
const MAX_WORDS: usize = 5000;
const SPEEDS: &[f64] = &[0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

thread_local! {
    static PLAYERS: RefCell<Vec<Rc<Player>>> = const { RefCell::new(Vec::new()) };
}

/// Pieces of at most `max` words, cut after a sentence end or line break when there is one.
pub fn split(text: &str, max: usize) -> Vec<String> {
    let mut words = Vec::new();
    let mut begin = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        match (c.is_whitespace(), begin) {
            (false, None) => begin = Some(i),
            (true, Some(b)) => {
                words.push((b, i));
                begin = None;
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let (mut start, mut boundary, mut count) = (0, 0, 0);
    for &(b, e) in &words {
        if count == max {
            let cut = if boundary > start { boundary } else { b };
            out.push(text[start..cut].trim().to_string());
            count = text[cut..b].split_whitespace().count();
            start = cut;
        }
        count += 1;
        let line_break = text[e..].chars().take_while(|c| c.is_whitespace()).any(|c| c == '\n');
        if line_break || text[b..e].ends_with(['.', '!', '?', '…', ';', ':']) {
            boundary = e;
        }
    }
    out.push(text[start..].trim().to_string());
    out.retain(|s| !s.is_empty());
    out
}

fn synthesize(url: &str, provider: &str, text: &str, out: &Path) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(900))).build().into();
    let body = serde_json::json!({ "text": text, "provider": provider }).to_string();
    let mut resp = agent.post(url).header("Content-Type", "application/json").send(body).map_err(|e| e.to_string())?;
    let mut f = std::fs::File::create(out).map_err(|e| e.to_string())?;
    std::io::copy(&mut resp.body_mut().as_reader(), &mut f).map_err(|e| e.to_string())?;
    Ok(())
}

/// TTS server URL and provider; `done` runs after Save.
pub fn settings(parent: &gtk::Window, done: impl Fn() + 'static) {
    let (url, provider) = crate::viewprops::tts();
    let (win, body) = crate::dialogs::dialog(parent, "Text to Speech", 460, -1);
    body.append(&gtk::Label::builder().label("Server URL (POST, JSON {text, provider} → mp3)").xalign(0.0).css_classes(["dim-label"]).build());
    let entry = gtk::Entry::builder().text(&url).placeholder_text("http://host:8016/synthesize").activates_default(true).build();
    body.append(&entry);
    body.append(&gtk::Label::builder().label("Provider").xalign(0.0).css_classes(["dim-label"]).build());
    let pick = gtk::DropDown::from_strings(PROVIDERS);
    pick.set_selected(PROVIDERS.iter().position(|p| *p == provider).unwrap_or(0) as u32);
    body.append(&pick);
    let ok = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).halign(gtk::Align::End).build();
    body.append(&ok);
    win.set_default_widget(Some(&ok));
    ok.connect_clicked(glib::clone!(#[weak] win, #[weak] entry, #[weak] pick, move |_| {
        crate::viewprops::set_tts(entry.text().trim(), PROVIDERS[pick.selected() as usize]);
        win.close();
        done();
    }));
    win.present();
    entry.grab_focus();
}

/// Reads `text` aloud in a new floating player (asks for the server first if none is set).
pub fn speak(app: &gtk::Application, text: String) {
    let (url, provider) = crate::viewprops::tts();
    if url.is_empty() {
        let Some(parent) = app.windows().into_iter().find(|w| w.is_visible()) else { return };
        let app = app.clone();
        settings(&parent, move || {
            if !crate::viewprops::tts().0.is_empty() {
                speak(&app, text.clone());
            }
        });
        return;
    }
    let player = match Player::new(app) {
        Ok(p) => p,
        Err(e) => {
            let n = gtk::gio::Notification::new("Text to Speech");
            n.set_body(Some(&e));
            return app.send_notification(None, &n);
        }
    };
    let parts = split(&text, MAX_WORDS);
    player.total.set(parts.len());
    player.status.set_text(&format!("Generating speech… ({} words)", text.split_whitespace().count()));
    let dir = glib::user_cache_dir().join("kolphin").join("tts");
    let _ = std::fs::create_dir_all(&dir);
    let stamp = glib::DateTime::now_local().map(|d| d.format("%Y%m%d-%H%M%S").unwrap().to_string()).unwrap_or_default();
    let (tx, rx) = async_channel::unbounded::<Result<PathBuf, String>>();
    std::thread::spawn(move || {
        for (i, text) in parts.iter().enumerate() {
            if tx.is_closed() {
                return;
            }
            let out = dir.join(format!("{stamp}-{}-{i}.mp3", std::process::id()));
            let res = synthesize(&url, &provider, text, &out).map(|_| out);
            let failed = res.is_err();
            if tx.send_blocking(res).is_err() || failed {
                return;
            }
        }
    });
    let weak = Rc::downgrade(&player);
    glib::spawn_future_local(async move {
        while let Ok(res) = rx.recv().await {
            let Some(p) = weak.upgrade() else {
                if let Ok(path) = res {
                    let _ = std::fs::remove_file(path);
                }
                return;
            };
            match res {
                Ok(path) => p.ready(path),
                Err(e) => p.status.set_text(&format!("TTS failed: {e}")),
            }
        }
    });
}

struct Player {
    win: gtk::Window,
    status: gtk::Label,
    play: gtk::Button,
    scale: gtk::Scale,
    time: gtk::Label,
    pipe: gst::Element,
    parts: RefCell<Vec<PathBuf>>,
    total: Cell<usize>,
    current: Cell<usize>,
    rate: Cell<f64>,
    /// Apply the speed once the newly loaded part can seek.
    rate_pending: Cell<bool>,
    /// The playing part ended before the next one arrived.
    waiting: Cell<bool>,
    ended: Cell<bool>,
    bus_watch: RefCell<Option<gst::bus::BusWatchGuard>>,
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl Player {
    fn new(app: &gtk::Application) -> Result<Rc<Self>, String> {
        gst::init().map_err(|e| e.to_string())?;
        let pipe = gst::ElementFactory::make("playbin").build().map_err(|_| "GStreamer playbin is missing (install gstreamer1.0-plugins-base)".to_string())?;
        // Keeps the pitch when the speed changes.
        if let Ok(tempo) = gst::ElementFactory::make("scaletempo").build() {
            pipe.set_property("audio-filter", &tempo);
        }

        let close = gtk::Button::builder().icon_name("window-close-symbolic").css_classes(["shelf-round"]).valign(gtk::Align::Center).build();
        let status = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["shelf-hint"]).build();
        let gear = gtk::Button::builder().icon_name("emblem-system-symbolic").tooltip_text("Text to Speech settings").css_classes(["shelf-round"]).valign(gtk::Align::Center).build();
        let top = gtk::Box::builder().spacing(4).build();
        top.append(&close);
        top.append(&status);
        top.append(&gear);
        let handle = gtk::WindowHandle::builder().child(&top).build();

        let play = gtk::Button::builder().icon_name("media-playback-start-symbolic").css_classes(["shelf-round"]).sensitive(false).valign(gtk::Align::Center).build();
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        scale.set_hexpand(true);
        scale.set_draw_value(false);
        let time = gtk::Label::builder().label("0:00 / 0:00").css_classes(["numeric", "dim-label"]).build();
        let labels: Vec<String> = SPEEDS.iter().map(|s| format!("{s}×")).collect();
        let speed = gtk::DropDown::from_strings(&labels.iter().map(String::as_str).collect::<Vec<_>>());
        speed.set_selected(1);
        speed.set_valign(gtk::Align::Center);
        let row = gtk::Box::builder().spacing(6).margin_end(10).build();
        row.append(&play);
        row.append(&scale);
        row.append(&time);
        row.append(&speed);

        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).width_request(440).margin_bottom(4).build();
        body.append(&handle);
        body.append(&row);
        let card = gtk::Box::builder().css_classes(["shelf"]).build();
        card.append(&body);
        let win = gtk::Window::builder().application(app).title("Kolphin Speech").decorated(false).resizable(false).css_classes(["shelf-window"]).child(&card).build();

        let p = Rc::new(Player {
            win,
            status,
            play,
            scale,
            time,
            pipe,
            parts: Default::default(),
            total: Cell::new(1),
            current: Cell::new(0),
            rate: Cell::new(1.0),
            rate_pending: Cell::new(false),
            waiting: Cell::new(false),
            ended: Cell::new(false),
            bus_watch: Default::default(),
        });
        let weak = Rc::downgrade(&p);
        let bus = p.pipe.bus().ok_or("no GStreamer bus")?;
        let guard = bus
            .add_watch_local(glib::clone!(#[strong] weak, move |_, msg| {
                if let Some(p) = weak.upgrade() {
                    p.on_message(msg);
                }
                glib::ControlFlow::Continue
            }))
            .map_err(|e| e.to_string())?;
        p.bus_watch.replace(Some(guard));

        close.connect_clicked(glib::clone!(#[strong] weak, move |_| {
            if let Some(p) = weak.upgrade() {
                p.win.close();
            }
        }));
        p.win.connect_close_request(glib::clone!(#[strong] weak, move |_| {
            if let Some(p) = weak.upgrade() {
                p.shutdown();
            }
            glib::Propagation::Proceed
        }));
        gear.connect_clicked(glib::clone!(#[strong] weak, move |_| {
            if let Some(p) = weak.upgrade() {
                settings(&p.win, || {});
            }
        }));
        p.play.connect_clicked(glib::clone!(#[strong] weak, move |_| {
            if let Some(p) = weak.upgrade() {
                p.toggle();
            }
        }));
        p.scale.connect_change_value(glib::clone!(#[strong] weak, move |_, _, v| {
            if let Some(p) = weak.upgrade() {
                p.seek(gst::ClockTime::from_nseconds((v.max(0.0) * 1e9) as u64));
            }
            glib::Propagation::Proceed
        }));
        speed.connect_selected_notify(glib::clone!(#[strong] weak, move |d| {
            let Some(p) = weak.upgrade() else { return };
            p.rate.set(SPEEDS[d.selected() as usize]);
            if let Some(pos) = p.pipe.query_position::<gst::ClockTime>() {
                p.seek(pos);
            }
        }));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(#[strong] weak, move |_, key, _, _| {
            let Some(p) = weak.upgrade() else { return glib::Propagation::Proceed };
            match key {
                gtk::gdk::Key::space => p.toggle(),
                gtk::gdk::Key::Escape => p.win.close(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        }));
        p.win.add_controller(keys);
        glib::timeout_add_local(Duration::from_millis(250), glib::clone!(#[strong] weak, move || {
            let Some(p) = weak.upgrade() else { return glib::ControlFlow::Break };
            p.tick();
            glib::ControlFlow::Continue
        }));

        let pos = crate::shelf::x11_pointer();
        p.win.present();
        if let Some((x, y)) = pos {
            crate::shelf::x11_place(&p.win, (x - 220).max(0), (y - 40).max(0));
        }
        PLAYERS.with(|l| l.borrow_mut().push(p.clone()));
        Ok(p)
    }

    fn label(&self, text: &str) {
        let n = self.total.get();
        if n > 1 {
            self.status.set_text(&format!("Part {}/{n} · {text}", self.current.get() + 1));
        } else {
            self.status.set_text(text);
        }
    }

    /// A part finished generating.
    fn ready(&self, path: PathBuf) {
        self.parts.borrow_mut().push(path);
        let n = self.parts.borrow().len();
        if n == 1 {
            self.load(0);
        } else if self.waiting.get() && n == self.current.get() + 1 {
            self.waiting.set(false);
            self.load(n - 1);
        }
    }

    fn load(&self, i: usize) {
        let Some(path) = self.parts.borrow().get(i).cloned() else { return };
        self.current.set(i);
        self.ended.set(false);
        let _ = self.pipe.set_state(gst::State::Null);
        self.pipe.set_property("uri", glib::filename_to_uri(&path, None).unwrap_or_default().as_str());
        self.rate_pending.set(self.rate.get() != 1.0);
        let _ = self.pipe.set_state(gst::State::Playing);
        self.play.set_sensitive(true);
        self.play.set_icon_name("media-playback-pause-symbolic");
        self.label("Playing");
    }

    fn toggle(&self) {
        if self.ended.get() {
            return self.load(0);
        }
        if self.parts.borrow().is_empty() {
            return;
        }
        let playing = self.pipe.current_state() == gst::State::Playing;
        let _ = self.pipe.set_state(if playing { gst::State::Paused } else { gst::State::Playing });
        self.play.set_icon_name(if playing { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" });
        self.label(if playing { "Paused" } else { "Playing" });
    }

    fn seek(&self, pos: gst::ClockTime) {
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
        let _ = self.pipe.seek(self.rate.get(), flags, gst::SeekType::Set, pos, gst::SeekType::None, gst::ClockTime::NONE);
    }

    fn on_message(&self, msg: &gst::Message) {
        use gst::MessageView;
        match msg.view() {
            MessageView::AsyncDone(_) if self.rate_pending.replace(false) => self.seek(gst::ClockTime::ZERO),
            MessageView::Eos(_) => {
                let next = self.current.get() + 1;
                if next < self.parts.borrow().len() {
                    self.load(next);
                } else if next < self.total.get() {
                    self.waiting.set(true);
                    self.current.set(next);
                    self.label("Generating…");
                } else {
                    self.ended.set(true);
                    self.play.set_icon_name("media-playback-start-symbolic");
                    self.label("Finished");
                }
            }
            MessageView::Error(e) => self.status.set_text(&format!("Playback failed: {}", e.error())),
            _ => {}
        }
    }

    fn tick(&self) {
        let (Some(pos), Some(dur)) = (self.pipe.query_position::<gst::ClockTime>(), self.pipe.query_duration::<gst::ClockTime>()) else { return };
        let (pos, dur) = (pos.nseconds() as f64 / 1e9, dur.nseconds() as f64 / 1e9);
        if dur > 0.0 {
            self.scale.set_range(0.0, dur);
            self.scale.set_value(pos);
            self.time.set_text(&format!("{} / {}", clock(pos), clock(dur)));
        }
    }

    /// Stops playback and removes this player's mp3s.
    fn shutdown(&self) {
        let _ = self.pipe.set_state(gst::State::Null);
        self.bus_watch.take();
        for p in self.parts.borrow_mut().drain(..) {
            let _ = std::fs::remove_file(p);
        }
        PLAYERS.with(|l| l.borrow_mut().retain(|p| !std::ptr::eq(Rc::as_ptr(p), self)));
    }
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn splits_at_sentences() {
        assert_eq!(split("  one two.  ", 5), ["one two."]);
        assert_eq!(split("a b. c d e. f", 3), ["a b.", "c d e.", "f"]);
        // No sentence end within the limit: hard cut.
        assert_eq!(split("a b c d e", 2), ["a b", "c d", "e"]);
        assert_eq!(split("a b\nc d e", 3), ["a b", "c d e"]);
        assert!(split(" \n ", 5).is_empty());
    }
}
