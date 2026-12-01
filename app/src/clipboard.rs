//! Cut / copy / paste of files through the system clipboard (Nautilus/GNOME format).
use crate::ops;
use crate::notify::{self, ToastExt};
use crate::pane::Pane;
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::path::PathBuf;
use std::rc::Rc;

const GNOME: &str = "x-special/gnome-copied-files";

pub fn copy(pane: &Pane, cut: bool, toasts: &gtk::Overlay) {
    let paths = pane.selected_paths();
    if paths.is_empty() {
        toasts.add_toast(notify::Toast::new("Nothing selected"));
        return;
    }
    let uris: Vec<String> = paths.iter().map(|p| gio::File::for_path(p).uri().to_string()).collect();
    let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
    let provider = gdk::ContentProvider::new_union(&[
        gdk::ContentProvider::for_bytes(GNOME, &glib::Bytes::from_owned(gnome.into_bytes())),
        gdk::ContentProvider::for_bytes("text/uri-list", &glib::Bytes::from_owned((uris.join("\r\n") + "\r\n").into_bytes())),
        gdk::ContentProvider::for_value(&text.to_value()),
    ]);
    if pane.root.clipboard().set_content(Some(&provider)).is_ok() {
        toasts.add_toast(notify::Toast::new(&format!("{} {} item(s)", if cut { "Cut" } else { "Copied" }, paths.len())));
    }
}

pub fn paste(pane: &Rc<Pane>, toasts: &gtk::Overlay) {
    let clip = pane.root.clipboard();
    let dest = pane.path();
    glib::spawn_future_local(glib::clone!(#[weak] toasts, async move {
        let Some((cut, sources)) = read_files(&clip).await else {
            toasts.add_toast(notify::Toast::new("The clipboard has no files"));
            return;
        };
        if sources.is_empty() {
            return;
        }
        if cut {
            let _ = clip.set_content(None::<&gdk::ContentProvider>);
        }
        run_transfer(&toasts, sources, dest, cut);
    }));
}

/// (cut?, paths) of files on the clipboard; None when it holds none.
async fn read_files(clip: &gdk::Clipboard) -> Option<(bool, Vec<PathBuf>)> {
    let (stream, mime) = clip.read_future(&[GNOME, "text/uri-list"], glib::Priority::DEFAULT).await.ok()?;
    let out = gio::MemoryOutputStream::new_resizable();
    let flags = gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
    out.splice_future(&stream, flags, glib::Priority::DEFAULT).await.ok()?;
    Some(parse(&mime, &String::from_utf8_lossy(&out.steal_as_bytes())))
}

/// Files on the clipboard; otherwise a copied image (a screenshot, an image from a browser) or text, saved as a
/// PNG or .txt in ~/.cache/kolphin/pasted so it has a path.
pub async fn read_files_or_image(clip: &gdk::Clipboard) -> Result<Vec<PathBuf>, String> {
    let formats = clip.formats();
    if formats.contain_mime_type(GNOME) || formats.contain_mime_type("text/uri-list") {
        if let Some((_, paths)) = read_files(clip).await.filter(|(_, p)| !p.is_empty()) {
            return Ok(paths);
        }
    }
    let new_file = |kind: &str, ext: &str| -> Result<PathBuf, String> {
        let dir = glib::user_cache_dir().join("kolphin").join("pasted");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let stamp = glib::DateTime::now_local().and_then(|t| t.format("%Y-%m-%d %H.%M.%S")).map_or_else(|_| "now".into(), |s| s.to_string());
        Ok(ops::unique(&dir.join(format!("Pasted {kind} {stamp}.{ext}"))))
    };
    if formats.contains_type(gdk::Texture::static_type()) || formats.mime_types().iter().any(|m| m.starts_with("image/")) {
        if let Ok(Some(texture)) = clip.read_texture_future().await {
            let path = new_file("image", "png")?;
            texture.save_to_png(&path).map_err(|e| e.to_string())?;
            return Ok(vec![path]);
        }
    }
    match clip.read_text_future().await {
        Ok(Some(text)) if !text.is_empty() => {
            let path = new_file("text", "txt")?;
            std::fs::write(&path, text.as_bytes()).map_err(|e| e.to_string())?;
            Ok(vec![path])
        }
        _ => Err("The clipboard has no files, image or text".into()),
    }
}

/// Start a copy/move job (asking first about name clashes) and show its progress in a toast with Cancel;
/// the result can be undone.
pub fn run_transfer(toasts: &gtk::Overlay, sources: Vec<PathBuf>, dest: PathBuf, cut: bool) {
    let clashes = ops::conflicts(&sources, &dest);
    let parent = toasts.root().and_downcast::<gtk::Window>();
    match parent {
        Some(parent) if clashes > 0 => {
            let name = dest.file_name().map_or("/".into(), |n| n.to_string_lossy().into_owned());
            let toasts = toasts.clone();
            let on_remote = crate::devices::is_remote(&dest);
            crate::dialogs::conflict(&parent, clashes, &name, on_remote, move |policy| start(&toasts, sources.clone(), dest.clone(), cut, policy));
        }
        _ => start(toasts, sources, dest, cut, ops::Conflict::KeepBoth),
    }
}

fn start(toasts: &gtk::Overlay, sources: Vec<PathBuf>, dest: PathBuf, cut: bool, policy: ops::Conflict) {
    use std::sync::atomic::Ordering::Relaxed;
    let ctl = std::sync::Arc::new(ops::Control::default());
    ctl.verify.store(crate::viewprops::verify_copies(), Relaxed);
    let (p, c) = (ctl.clone(), ctl.clone());
    let status = notify::Toast::builder()
        .title(if cut { "Moving…" } else { "Copying…" })
        .timeout(0)
        .on_button("Pause", move |b| {
            let paused = !p.pause.load(Relaxed);
            p.pause.store(paused, Relaxed);
            b.set_label(if paused { "Resume" } else { "Pause" });
        })
        .on_button("Cancel", move |_| c.cancel.store(true, Relaxed))
        .build();
    toasts.add_toast(status.clone());
    let rx = ops::transfer(sources, dest, cut, policy, ctl);
    let started = std::time::Instant::now();
    glib::spawn_future_local(glib::clone!(#[weak] toasts, async move {
        while let Ok(p) = rx.recv().await {
            match p.finished {
                None => status.set_title(&ops::describe(&p, cut, started)),
                Some(result) => {
                    status.dismiss();
                    let msg = match result {
                        Ok(undo) => {
                            ops::record(undo);
                            format!("{} {} item(s) · Ctrl+Z to undo", if cut { "Moved" } else { "Copied" }, p.done_items)
                        }
                        Err(e) if e == "Cancelled" => format!("{} cancelled", if cut { "Move" } else { "Copy" }),
                        Err(e) => format!("{} failed: {e}", if cut { "Move" } else { "Copy" }),
                    };
                    toasts.add_toast(notify::Toast::new(&msg));
                    return;
                }
            }
        }
    }));
}

/// (cut?, local paths) from clipboard text.
fn parse(mime: &str, text: &str) -> (bool, Vec<PathBuf>) {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let (cut, uris) = if mime == GNOME { (lines.first() == Some(&"cut"), lines.get(1..).unwrap_or_default()) } else { (false, &lines[..]) };
    (cut, uris.iter().filter_map(|u| gio::File::for_uri(u).path()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clipboard() {
        let (cut, p) = parse(GNOME, "cut\nfile:///tmp/a%20b\nfile:///tmp/c");
        assert!(cut);
        assert_eq!(p, [PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")]);
        let (cut, p) = parse("text/uri-list", "# comment\r\nfile:///x\r\n");
        assert!(!cut);
        assert_eq!(p, [PathBuf::from("/x")]);
    }
}
