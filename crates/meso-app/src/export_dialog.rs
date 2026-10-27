/*
 * Developer-only (`meso --dev`) dialog for exporting nowcast research scenarios.
 */

use gtk4::prelude::*;
use gtk4::{Box as GBox, Button, DropDown, Entry, Label, Orientation, SpinButton, Window};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::Config;
use crate::runtime;

const REGIMES: [&str; 6] = [
    "frontal",
    "convective severe",
    "convective non-severe",
    "clear",
    "winter",
    "misc",
];

static DEV_MODE: AtomicBool = AtomicBool::new(false);

pub fn set_dev_mode(enabled: bool) {
    DEV_MODE.store(enabled, Ordering::Relaxed);
}

pub fn dev_mode() -> bool {
    DEV_MODE.load(Ordering::Relaxed)
}

fn default_scenarios_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "Meso")
        .map(|p| p.data_dir().join("scenarios"))
        .unwrap_or_else(|| PathBuf::from("scenarios"))
}

fn field(content: &GBox, label: &str, widget: &impl IsA<gtk4::Widget>) {
    let row = GBox::new(Orientation::Horizontal, 8);
    let lbl = Label::new(Some(label));
    lbl.set_width_chars(12);
    lbl.set_xalign(0.0);
    widget.set_hexpand(true);
    row.append(&lbl);
    row.append(widget);
    content.append(&row);
}

pub fn show_export_dialog(
    parent: &impl IsA<Window>,
    site: &str,
    shared_cfg: Rc<RefCell<Config>>,
) {
    let win = Window::new();
    win.set_title(Some("Export Nowcast Scenario"));
    win.set_transient_for(Some(parent));
    win.set_modal(true);
    win.set_default_size(460, 340);

    let content = GBox::new(Orientation::Vertical, 8);
    for set in [
        GBox::set_margin_top,
        GBox::set_margin_bottom,
        GBox::set_margin_start,
        GBox::set_margin_end,
    ] {
        set(&content, 16);
    }

    let site_entry = Entry::new();
    site_entry.set_text(site);
    let tag_entry = DropDown::from_strings(&REGIMES);
    let frames_spin = SpinButton::with_range(30.0, 36.0, 1.0);
    frames_spin.set_value(36.0);
    let dir_entry = Entry::new();
    let saved_dir = shared_cfg.borrow().nowcast_export_dir.clone();
    if saved_dir.is_empty() {
        dir_entry.set_text(&default_scenarios_dir().to_string_lossy());
    } else {
        dir_entry.set_text(&saved_dir);
    }
    let desc_entry = Entry::new();
    field(&content, "Site", &site_entry);
    field(&content, "Regime", &tag_entry);
    field(&content, "Frames", &frames_spin);
    field(&content, "Output dir", &dir_entry);
    field(&content, "Description", &desc_entry);

    let note = Label::new(Some(
        "Exports the newest complete Level 2 scans (30–36) for the site.",
    ));
    note.set_halign(gtk4::Align::Start);
    note.add_css_class("dim-label");
    content.append(&note);

    let status = Label::new(None);
    status.set_halign(gtk4::Align::Start);
    status.set_wrap(true);
    status.set_selectable(true);
    content.append(&status);

    let buttons = GBox::new(Orientation::Horizontal, 8);
    buttons.set_halign(gtk4::Align::End);
    let open_btn = Button::with_label("Open folder");
    open_btn.set_visible(false);
    let start_btn = Button::with_label("Start export");
    start_btn.add_css_class("suggested-action");
    let close_btn = Button::with_label("Close");
    buttons.append(&open_btn);
    buttons.append(&start_btn);
    buttons.append(&close_btn);
    content.append(&buttons);
    win.set_child(Some(&content));

    {
        let win = win.clone();
        close_btn.connect_clicked(move |_| win.close());
    }

    let result_dir: std::rc::Rc<std::cell::RefCell<Option<PathBuf>>> = Default::default();
    {
        let result_dir = result_dir.clone();
        open_btn.connect_clicked(move |_| {
            if let Some(dir) = result_dir.borrow().as_ref() {
                let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
            }
        });
    }

    {
        let status = status.clone();
        let open_btn = open_btn.clone();
        start_btn.connect_clicked(move |btn| {
            let tag = REGIMES[(tag_entry.selected() as usize).min(REGIMES.len() - 1)].to_string();
            let site = site_entry.text().trim().to_string();
            if site.is_empty() {
                status.set_text("Site is required.");
                return;
            }
            let frames = frames_spin.value_as_int() as usize;
            let dir = PathBuf::from(dir_entry.text().trim());
            let desc = desc_entry.text().to_string();
            shared_cfg.borrow_mut().nowcast_export_dir = dir.to_string_lossy().into_owned();

            btn.set_sensitive(false);
            open_btn.set_visible(false);
            status.set_text("Starting…");
            let progress = Arc::new(Mutex::new(None));
            let stop = runtime::progress_poller(Arc::clone(&progress), status.clone());

            let (btn, status, open_btn, result_dir) = (
                btn.clone(),
                status.clone(),
                open_btn.clone(),
                result_dir.clone(),
            );
            runtime::spawn(
                async move {
                    meso_nowcast::export::export_site_scenario(
                        &site,
                        &tag,
                        frames,
                        &dir,
                        &desc,
                        move |stage| {
                            if let Ok(mut slot) = progress.lock() {
                                *slot = Some(stage.to_string());
                            }
                        },
                    )
                    .await
                    .map_err(|e| format!("{e:#}"))
                },
                move |result| {
                    stop.set(true);
                    btn.set_sensitive(true);
                    match result {
                        Ok(path) => {
                            status.set_text(&format!("Exported to {}", path.display()));
                            *result_dir.borrow_mut() = Some(path);
                            open_btn.set_visible(true);
                        }
                        Err(e) => status.set_text(&format!("Export failed: {e}")),
                    }
                },
            );
        });
    }

    win.present();
}
