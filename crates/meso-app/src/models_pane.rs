/*
 * SPC REFS Models viewer pane.
 *
 * Layout (horizontal Paned):
 *   Left  — image viewer (DrawingArea) + animation controls + status
 *   Right — collapsible TreeView of REFS products (category → product)
 *
 * Interaction:
 *   • Click a product row to load its first available forecast time
 *   • Animate or scrub through the field's forecast timeline
 *   • Refresh discovers the latest cycle and reloads the selected frame
 */

use chrono::Timelike;
use gtk4::prelude::*;
use gtk4::{
    Box as GBox, Button, CellRendererText, DrawingArea, DropDown, Label, Orientation, Paned,
    PolicyType, Scale, ScrolledWindow, SearchEntry, StringList, ToggleButton, TreeModelFilter,
    TreeStore, TreeView, TreeViewColumn,
};

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

use meso_data::models::ncep;

use crate::config::Config;
use crate::runtime;
use crate::ui::enable_status_copy;
use crate::{refs_products, refs_render};

// ── Model type selector ───────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum ActiveModel {
    Refs,
    Ncep(ncep::NcepModel),
}

struct CachedRefsFrame {
    pixbuf: gdk_pixbuf::Pixbuf,
    data: meso_data::models::refs::RefsFrame,
    status: String,
}

// shortcut: frames beyond 1 GiB are uncached; use disk-backed frames for longer animations.
const REFS_FRAME_CACHE_BYTES: usize = 1024 * 1024 * 1024;

impl ActiveModel {
    #[allow(dead_code)]
    fn label(&self) -> &str {
        match self {
            ActiveModel::Refs => "REFS",
            ActiveModel::Ncep(m) => m.label(),
        }
    }
}

// ── State ─────────────────────────────────────────────────────────────────────

struct ModelState {
    current_product_id: String,
    current_product_label: String,
    current_pixbuf: Option<gdk_pixbuf::Pixbuf>,
    // Model run initialization time (UTC) — used to display local valid times
    run_init_time: Option<chrono::DateTime<chrono::Utc>>,
    // Image-space zoom/pan
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    // Animation
    anim_frames: Vec<gdk_pixbuf::Pixbuf>,
    anim_timestamps: Vec<String>, // local valid-time strings, e.g. "05/23 06:00"
    anim_index: usize,
    // Active model type
    active_model: ActiveModel,
    // NCEP sector (e.g. "CONUS")
    ncep_sector: String,
    // NCEP run time string (YYYYMMDDHH)
    ncep_run: String,
    refs_run: Option<Arc<meso_data::models::refs::RefsRun>>,
    refs_prepared: Option<Arc<refs_render::Prepared>>,
    refs_data: Option<Rc<CachedRefsFrame>>,
    refs_frames: Vec<Option<Rc<CachedRefsFrame>>>,
    refs_cache_bytes: usize,
    refs_dates: Option<DrawingArea>,
    refs_options: refs_render::Options,
    refs_index: usize,
    refs_loading: bool,
    generation: Arc<AtomicU64>,
    load_gate: Arc<tokio::sync::Semaphore>,
}

impl Default for ModelState {
    fn default() -> Self {
        // Default to first product in catalog
        let cats = refs_products::CATEGORIES;
        let first = &cats[0].products[0];
        ModelState {
            current_product_id: first.id.to_string(),
            current_product_label: first.label.to_string(),
            current_pixbuf: None,
            run_init_time: None,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            anim_frames: Vec::new(),
            anim_timestamps: Vec::new(),
            anim_index: 0,
            active_model: ActiveModel::Refs,
            ncep_sector: "CONUS".to_string(),
            ncep_run: String::new(),
            refs_run: None,
            refs_prepared: None,
            refs_data: None,
            refs_frames: Vec::new(),
            refs_cache_bytes: 0,
            refs_dates: None,
            refs_options: refs_render::Options::default(),
            refs_index: 0,
            refs_loading: false,
            generation: Arc::new(AtomicU64::new(0)),
            load_gate: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
}

// ── Public builder ────────────────────────────────────────────────────────────

pub fn build_models_pane(shared_config: Rc<RefCell<Config>>) -> GBox {
    // Restore persisted model type and sector
    let saved_model_type = shared_config.borrow().ncep_model_type.clone();
    let saved_sector = shared_config.borrow().ncep_sector.clone();

    let initial_active_model = match saved_model_type.as_str() {
        "gfs" => ActiveModel::Ncep(ncep::NcepModel::Gfs),
        "nam" => ActiveModel::Ncep(ncep::NcepModel::Nam),
        "rap" => ActiveModel::Ncep(ncep::NcepModel::Rap),
        "hrrr" => ActiveModel::Ncep(ncep::NcepModel::Hrrr),
        _ => ActiveModel::Refs,
    };

    let initial_state = {
        let cats = refs_products::CATEGORIES;
        let first = &cats[0].products[0];
        ModelState {
            current_product_id: first.id.to_string(),
            current_product_label: first.label.to_string(),
            current_pixbuf: None,
            run_init_time: None,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            anim_frames: Vec::new(),
            anim_timestamps: Vec::new(),
            anim_index: 0,
            active_model: initial_active_model.clone(),
            ncep_sector: saved_sector.clone(),
            ncep_run: String::new(),
            refs_run: None,
            refs_prepared: None,
            refs_data: None,
            refs_frames: Vec::new(),
            refs_cache_bytes: 0,
            refs_dates: None,
            refs_options: refs_render::Options::default(),
            refs_index: 0,
            refs_loading: false,
            generation: Arc::new(AtomicU64::new(0)),
            load_gate: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    };
    let state = Rc::new(RefCell::new(initial_state));
    let anim_running = Rc::new(Cell::new(false));
    let anim_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let slider_updating: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    let outer = GBox::new(Orientation::Vertical, 0);

    let paned = Paned::new(Orientation::Horizontal);
    paned.set_vexpand(true);
    paned.set_hexpand(true);

    // Restore or auto-fit position (right tree = ~25-28% of width)
    let saved_pos = shared_config.borrow().models_pane_position;
    if saved_pos > 0 {
        paned.set_position(saved_pos);
    } else {
        let p_clone = paned.clone();
        paned.connect_realize(move |_| {
            let w = p_clone.width();
            if w > 10 {
                p_clone.set_position((w as f64 * 0.74) as i32);
            }
        });
    }

    // Save position changes back to config
    {
        let cfg = Rc::clone(&shared_config);
        paned.connect_position_notify(move |p| {
            cfg.borrow_mut().models_pane_position = p.position();
        });
    }

    // ── Left: image viewer + controls ─────────────────────────────────────────
    let left = GBox::new(Orientation::Vertical, 0);

    // Toolbar
    let toolbar = GBox::new(Orientation::Horizontal, 4);
    toolbar.set_margin_start(4);
    toolbar.set_margin_end(4);
    toolbar.set_margin_top(4);
    toolbar.set_margin_bottom(4);

    let refresh_btn = Button::with_label("⟳ Refresh");
    let anim_btn = Button::with_label("▶ Animate");
    toolbar.append(&refresh_btn);
    toolbar.append(&anim_btn);
    left.append(&toolbar);

    // Drawing area
    let drawing_area = DrawingArea::new();
    drawing_area.set_hexpand(true);
    drawing_area.set_vexpand(true);

    // Draw callback
    {
        let state_d = Rc::clone(&state);
        drawing_area.set_draw_func(move |_da, cr, w, h| {
            let st = state_d.borrow();
            let widget_w = w as f64;
            let widget_h = h as f64;

            // Black background
            cr.set_source_rgb(0.0, 0.0, 0.0);
            let _ = cr.paint();

            if let Some(pb) = &st.current_pixbuf {
                let img_w = pb.width() as f64;
                let img_h = pb.height() as f64;
                let fit = (widget_w / img_w).min(widget_h / img_h);
                let scale = fit * st.zoom;
                let x = (widget_w - img_w * scale) / 2.0 - st.pan_x * scale;
                let y = (widget_h - img_h * scale) / 2.0 - st.pan_y * scale;
                cr.translate(x, y);
                cr.scale(scale, scale);
                cr.set_source_pixbuf(pb, 0.0, 0.0);
                let _ = cr.paint();
            } else {
                let lbl = &st.current_product_label;
                cr.set_source_rgb(0.7, 0.7, 0.7);
                cr.select_font_face(
                    "Sans",
                    gtk4::cairo::FontSlant::Normal,
                    gtk4::cairo::FontWeight::Normal,
                );
                cr.set_font_size(14.0);
                if let Ok(ext) = cr.text_extents(lbl) {
                    cr.move_to((widget_w - ext.width()) / 2.0, widget_h / 2.0);
                    let _ = cr.show_text(lbl);
                }
            }

            // Draw current frame label (top-left)
            if !st.anim_timestamps.is_empty() {
                if let Some(ts) = st.anim_timestamps.get(st.anim_index) {
                    cr.identity_matrix();
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
                    cr.rectangle(4.0, 4.0, 120.0, 22.0);
                    let _ = cr.fill();
                    cr.set_source_rgb(1.0, 1.0, 1.0);
                    cr.select_font_face(
                        "Monospace",
                        gtk4::cairo::FontSlant::Normal,
                        gtk4::cairo::FontWeight::Bold,
                    );
                    cr.set_font_size(12.0);
                    cr.move_to(8.0, 20.0);
                    let _ = cr.show_text(ts);
                }
            }
        });
    }

    // Scroll to zoom
    {
        let state_z = Rc::clone(&state);
        let da_z = drawing_area.clone();
        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(move |_, _dx, dy| {
            let factor = if dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
            let (wx, wy) = (da_z.width() as f64 / 2.0, da_z.height() as f64 / 2.0);
            zoom_model_around(
                &mut state_z.borrow_mut(),
                (wx, wy),
                factor,
                da_z.width() as f64,
                da_z.height() as f64,
            );
            da_z.queue_draw();
            glib::Propagation::Stop
        });
        drawing_area.add_controller(scroll);
    }

    // Drag to pan
    {
        let state_p = Rc::clone(&state);
        let da_p = drawing_area.clone();
        let drag_start: Rc<RefCell<Option<(f64, f64)>>> = Rc::new(RefCell::new(None));
        let pan_origin: Rc<RefCell<(f64, f64)>> = Rc::new(RefCell::new((0.0, 0.0)));

        let drag = gtk4::GestureDrag::new();
        {
            let ds = Rc::clone(&drag_start);
            let po = Rc::clone(&pan_origin);
            let st_c = Rc::clone(&state_p);
            drag.connect_drag_begin(move |_, x, y| {
                *ds.borrow_mut() = Some((x, y));
                let st = st_c.borrow();
                *po.borrow_mut() = (st.pan_x, st.pan_y);
            });
        }
        {
            let ds = Rc::clone(&drag_start);
            let po = Rc::clone(&pan_origin);
            let st_c = Rc::clone(&state_p);
            let da_c = da_p.clone();
            drag.connect_drag_update(move |_, ox, oy| {
                let _ = &ds;
                let (origin_x, origin_y) = *po.borrow();
                let pb_size = st_c
                    .borrow()
                    .current_pixbuf
                    .as_ref()
                    .map(|pb| (pb.width() as f64, pb.height() as f64))
                    .unwrap_or((1.0, 1.0));
                let fit = (da_c.width() as f64 / pb_size.0).min(da_c.height() as f64 / pb_size.1);
                let scale = fit * st_c.borrow().zoom;
                let mut st = st_c.borrow_mut();
                st.pan_x = origin_x - ox / scale;
                st.pan_y = origin_y - oy / scale;
                drop(st);
                da_c.queue_draw();
            });
        }
        drawing_area.add_controller(drag);
    }

    left.append(&drawing_area);

    // Timeline scrubber
    let timeline = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 1.0);
    timeline.set_hexpand(true);
    timeline.set_draw_value(false);
    timeline.set_sensitive(false);
    timeline.set_margin_start(16);
    timeline.set_margin_end(16);
    timeline.set_tooltip_text(Some("Forecast valid times (local time)"));
    let timeline_dates = DrawingArea::new();
    timeline_dates.set_content_height(18);
    timeline_dates.set_margin_start(16);
    timeline_dates.set_margin_end(16);
    {
        let state = Rc::downgrade(&state);
        let timeline = timeline.downgrade();
        timeline_dates.set_draw_func(move |area, cr, width, _| {
            let (Some(state), Some(timeline)) = (state.upgrade(), timeline.upgrade()) else {
                return;
            };
            let st = state.borrow();
            let Some(prepared) = &st.refs_prepared else {
                return;
            };
            if st.active_model != ActiveModel::Refs || prepared.valid_times.len() != prepared.times
            {
                return;
            }
            let (_, dates) = refs_timeline_labels(&prepared.valid_times, &chrono::Local);
            let range = timeline.range_rect();
            let (start, end) = timeline.slider_range();
            let Some(origin) = timeline.compute_point(area, &gtk4::graphene::Point::new(0.0, 0.0))
            else {
                return;
            };
            let center = f64::from(origin.x()) + f64::from(start + end) / 2.0;
            let span = timeline.adjustment().upper() - timeline.adjustment().lower();
            let step = if span > 0.0 {
                f64::from(range.width() - range.height()) / span
            } else {
                0.0
            };
            let color = area.color();
            cr.set_source_rgba(
                color.red().into(),
                color.green().into(),
                color.blue().into(),
                color.alpha().into(),
            );
            cr.set_font_size(12.0);
            let measurements: Result<Vec<_>, gtk4::cairo::Error> = dates
                .iter()
                .map(|(index, text)| {
                    let extents = cr.text_extents(text)?;
                    Ok((
                        center + (*index as f64 - timeline.value()) * step,
                        extents.width(),
                        extents.x_bearing(),
                    ))
                })
                .collect();
            let Ok(measurements) = measurements else {
                return;
            };
            let positions = refs_date_positions(&measurements, f64::from(width));
            for ((_, text), (position, (_, _, bearing))) in
                dates.iter().zip(positions.iter().zip(&measurements))
            {
                if let Some(position) = position {
                    cr.move_to(position - bearing, 13.0);
                    let _ = cr.show_text(text);
                }
            }
        });
    }
    state.borrow_mut().refs_dates = Some(timeline_dates.clone());
    let timeline_box = GBox::new(Orientation::Vertical, 0);
    timeline_box.append(&timeline);
    timeline_box.append(&timeline_dates);
    let timeline_scroll = ScrolledWindow::new();
    timeline_scroll.set_policy(PolicyType::Automatic, PolicyType::Never);
    timeline_scroll.set_child(Some(&timeline_box));
    left.append(&timeline_scroll);

    let legend = DrawingArea::new();
    legend.set_content_height(36);
    {
        let state = Rc::clone(&state);
        legend.set_draw_func(move |_, cr, width, _| {
            let st = state.borrow();
            if st.active_model != ActiveModel::Refs {
                return;
            }
            let Some(product) = refs_products::product(&st.current_product_id) else {
                return;
            };
            let x0 = 5.0;
            let step = (width as f64 - 10.0).max(1.0) / product.colors.len() as f64;
            for (i, stop) in product.colors.iter().enumerate() {
                cr.set_source_rgb(
                    stop.rgb[0] as f64 / 255.0,
                    stop.rgb[1] as f64 / 255.0,
                    stop.rgb[2] as f64 / 255.0,
                );
                cr.rectangle(x0 + i as f64 * step, 0.0, step + 0.5, 12.0);
                let _ = cr.fill();
            }
            cr.set_source_rgb(0.7, 0.7, 0.7);
            cr.set_font_size(10.0);
            let stride = product.colors.len().div_ceil(6);
            for (i, stop) in product.colors.iter().enumerate().step_by(stride) {
                cr.move_to(x0 + i as f64 * step, 25.0);
                let _ = cr.show_text(&format!("{}", stop.value));
            }
            let text = product.units;
            if let Ok(ext) = cr.text_extents(text) {
                cr.move_to(width as f64 - ext.width() - 5.0, 25.0);
                let _ = cr.show_text(text);
            }
        });
    }
    left.append(&legend);
    let readout = Label::new(None);
    readout.set_halign(gtk4::Align::Start);
    readout.set_margin_start(4);
    left.append(&readout);
    {
        let state = Rc::clone(&state);
        let da = drawing_area.clone();
        let readout_c = readout.clone();
        let motion = gtk4::EventControllerMotion::new();
        motion.connect_motion(move |_, wx, wy| {
            let st = state.borrow();
            let (Some(cached), Some(pb), Some(product)) = (
                st.refs_data.as_ref(),
                st.current_pixbuf.as_ref(),
                refs_products::product(&st.current_product_id),
            ) else {
                readout_c.set_text("");
                return;
            };
            let frame = &cached.data;
            if st.active_model != ActiveModel::Refs {
                return;
            }
            let fit = (da.width() as f64 / pb.width() as f64)
                .min(da.height() as f64 / pb.height() as f64);
            let scale = fit * st.zoom;
            if scale <= 0.0 {
                return;
            }
            let x = ((wx - da.width() as f64 / 2.0) / scale + pb.width() as f64 / 2.0 + st.pan_x)
                .floor() as isize;
            let y = ((wy - da.height() as f64 / 2.0) / scale + pb.height() as f64 / 2.0 + st.pan_y)
                .floor() as isize;
            if x < 0 || y < 0 || x >= frame.width as isize || y >= frame.height as isize {
                readout_c.set_text("");
                return;
            }
            let gy = frame.height - 1 - y as usize;
            let value = frame.values[gy * frame.width + x as usize];
            let Some(point) = frame.projection.latlon_at(x as f64, gy as f64) else {
                return;
            };
            if value.is_finite() {
                let interpolated = if matches!(product.source, refs_products::Source::Ensemble) {
                    ""
                } else {
                    " (interpolated)"
                };
                readout_c.set_text(&format!(
                    "{:.2}° {:+.2}°  |  {:.2} {}{}",
                    point.lat, point.lon, value, product.units, interpolated
                ));
            } else {
                readout_c.set_text("No data");
            }
        });
        let readout_c = readout.clone();
        motion.connect_leave(move |_| readout_c.set_text(""));
        drawing_area.add_controller(motion);
    }

    let status = Label::new(Some("Select a product from the list →"));

    // Timeline scrubber handler
    {
        let state_tl = Rc::clone(&state);
        let da_tl = drawing_area.clone();
        let su_tl = Rc::clone(&slider_updating);
        let status_tl = status.clone();
        timeline.connect_value_changed(move |scale| {
            if su_tl.get() {
                return;
            }
            let idx = scale.value() as usize;
            let mut st = state_tl.borrow_mut();
            if st.active_model == ActiveModel::Refs {
                if st.refs_prepared.as_ref().is_some_and(|p| idx < p.times) {
                    st.refs_index = idx;
                    drop(st);
                    load_refs_frame(Rc::clone(&state_tl), da_tl.clone(), status_tl.clone());
                }
                return;
            }
            let n = st.anim_frames.len();
            if n == 0 || idx >= n {
                return;
            }
            st.anim_index = idx;
            st.current_pixbuf = Some(st.anim_frames[idx].clone());
            drop(st);
            da_tl.queue_draw();
        });
    }

    // Status label
    status.set_halign(gtk4::Align::Start);
    status.set_margin_start(4);
    status.set_margin_bottom(4);
    enable_status_copy(&status);
    left.append(&status);

    paned.set_start_child(Some(&left));

    // ── Right: search + favorites + collapsible product tree ─────────────────
    let right_box = GBox::new(Orientation::Vertical, 0);

    // ── Model type + sector selector row ──────────────────────────────────────
    let model_toolbar = GBox::new(Orientation::Horizontal, 4);
    model_toolbar.set_margin_start(4);
    model_toolbar.set_margin_end(4);
    model_toolbar.set_margin_top(4);
    model_toolbar.set_margin_bottom(2);

    const MODEL_IDS: &[&str] = &["refs", "gfs", "nam", "rap", "hrrr"];
    let model_combo = DropDown::from_strings(&["REFS", "GFS", "NAM", "RAP", "HRRR"]);
    model_combo.set_tooltip_text(Some("Model type"));
    // Don't set active here — we'll do it after the tree + handler are wired
    model_combo.set_hexpand(true);

    let sector_strings = StringList::new(&["CONUS"]);
    let sector_combo = DropDown::new(Some(sector_strings.clone()), gtk4::Expression::NONE);
    sector_combo.set_tooltip_text(Some("Area / Sector"));
    sector_combo.set_selected(0);
    sector_combo.set_visible(!matches!(initial_active_model, ActiveModel::Refs));
    let updating_sector = Rc::new(Cell::new(false));

    model_toolbar.append(&model_combo);
    model_toolbar.append(&sector_combo);
    right_box.append(&model_toolbar);

    let refs_controls = GBox::new(Orientation::Vertical, 2);
    refs_controls.set_margin_start(4);
    refs_controls.set_margin_end(4);
    refs_controls.set_visible(matches!(initial_active_model, ActiveModel::Refs));
    let member_strings = StringList::new(&[]);
    let member_combo = DropDown::new(Some(member_strings.clone()), gtk4::Expression::NONE);
    member_combo.set_tooltip_text(Some("REFS ensemble member"));
    member_combo.set_visible(false);
    refs_controls.append(&member_combo);
    let layers_expander = gtk4::Expander::new(Some("REFS layers and overlays"));
    let layers_box = GBox::new(Orientation::Vertical, 2);
    let product_layers: Vec<gtk4::CheckButton> = (0..4).map(|_| gtk4::CheckButton::new()).collect();
    for button in &product_layers {
        button.set_visible(false);
        layers_box.append(button);
    }
    let terrain_button = gtk4::CheckButton::with_label("Terrain");
    terrain_button.set_active(true);
    let roads_button = gtk4::CheckButton::with_label("Major highways");
    let cwa_button = gtk4::CheckButton::with_label("NWS forecast-office boundaries");
    let artcc_button = gtk4::CheckButton::with_label("FAA low-altitude ARTCC boundaries");
    let convective_button = gtk4::CheckButton::with_label("SPC convective outlook");
    let fire_button = gtk4::CheckButton::with_label("SPC fire outlook");
    for button in [
        &terrain_button,
        &roads_button,
        &cwa_button,
        &artcc_button,
        &convective_button,
        &fire_button,
    ] {
        layers_box.append(button);
    }
    layers_expander.set_child(Some(&layers_box));
    refs_controls.append(&layers_expander);
    right_box.append(&refs_controls);
    let updating_refs_controls = Rc::new(Cell::new(false));
    let updating_favorite = Rc::new(Cell::new(false));

    // Top bar: search entry + favorite toggle
    let tree_toolbar = GBox::new(Orientation::Horizontal, 4);
    tree_toolbar.set_margin_start(4);
    tree_toolbar.set_margin_end(4);
    tree_toolbar.set_margin_top(4);
    tree_toolbar.set_margin_bottom(2);

    let search_entry = SearchEntry::new();
    search_entry.set_hexpand(true);
    search_entry.set_placeholder_text(Some("Filter products…"));

    let fav_btn = ToggleButton::new();
    fav_btn.set_label("☆");
    fav_btn.set_tooltip_text(Some("Toggle favorite"));
    fav_btn.set_sensitive(false); // enabled when a product is selected

    tree_toolbar.append(&search_entry);
    tree_toolbar.append(&fav_btn);
    right_box.append(&tree_toolbar);

    let tree_scroll = ScrolledWindow::new();
    tree_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    tree_scroll.set_vexpand(true);
    tree_scroll.set_hexpand(false);
    tree_scroll.set_min_content_width(280);

    // TreeStore: col 0 = display label (String), col 1 = product_id (String),
    //            col 2 = visible (bool) — managed by search filter
    let store = TreeStore::new(&[glib::Type::STRING, glib::Type::STRING, glib::Type::BOOL]);

    // Helper: populate product rows into a parent iter
    let populate_products = |parent: Option<&gtk4::TreeIter>,
                             products: &[refs_products::Product]| {
        for prod in products {
            let iter = store.append(parent);
            store.set(&iter, &[(0, &prod.label), (1, &prod.id), (2, &true)]);
        }
    };

    // ── Favorites category ────────────────────────────────────────────────────
    let fav_cat_iter: Rc<RefCell<Option<gtk4::TreeIter>>> = Rc::new(RefCell::new(None));
    let fi = store.append(None);
    store.set(&fi, &[(0, &"⭐ Favorites"), (1, &""), (2, &true)]);
    *fav_cat_iter.borrow_mut() = Some(fi);
    // Populate saved favorites from config
    {
        let favs = shared_config.borrow().model_favorites.clone();
        let categories = refs_products::CATEGORIES;
        for fav_id in &favs {
            // Look up label in product catalog
            'outer: for cat in categories {
                for prod in cat.products {
                    if prod.id == fav_id.as_str() {
                        let iter = store.append(Some(&fi));
                        store.set(&iter, &[(0, &prod.label), (1, &prod.id), (2, &true)]);
                        break 'outer;
                    }
                }
            }
        }
    }
    // Hide favorites section if empty
    let fav_has_children = store.iter_has_child(&fi);
    store.set(&fi, &[(2, &fav_has_children)]);

    // ── Full product catalog ──────────────────────────────────────────────────
    let categories = refs_products::CATEGORIES;
    for cat in categories {
        let cat_iter = store.append(None);
        store.set(&cat_iter, &[(0, &cat.name), (1, &""), (2, &true)]);
        populate_products(Some(&cat_iter), cat.products);
    }

    // ── Filter model ──────────────────────────────────────────────────────────
    let filter = TreeModelFilter::new(&store, None);
    filter.set_visible_column(2);

    let tree_view = TreeView::with_model(&filter);
    tree_view.set_headers_visible(false);
    tree_view.set_enable_tree_lines(true);
    tree_view.set_activate_on_single_click(true);

    let renderer = CellRendererText::new();
    let col = TreeViewColumn::new();
    col.pack_start(&renderer, true);
    col.add_attribute(&renderer, "text", 0);
    tree_view.append_column(&col);

    // Expand all categories by default
    tree_view.expand_all();

    // ── Search filtering ──────────────────────────────────────────────────────
    {
        let store_s = store.clone();
        let filter_s = filter.clone();
        search_entry.connect_search_changed(move |entry| {
            let query = entry.text().to_lowercase();
            // Walk categories
            if let Some(cat_iter) = store_s.iter_first() {
                loop {
                    let cat_id: String = store_s.get::<String>(&cat_iter, 1);
                    if cat_id.is_empty() {
                        // It's a category row — update product children visibility
                        let mut any_visible = false;
                        if let Some(child) = store_s.iter_children(Some(&cat_iter)) {
                            loop {
                                let label: String = store_s.get::<String>(&child, 0);
                                let visible =
                                    query.is_empty() || label.to_lowercase().contains(&query);
                                store_s.set(&child, &[(2, &visible)]);
                                if visible {
                                    any_visible = true;
                                }
                                if !store_s.iter_next(&child) {
                                    break;
                                }
                            }
                        }
                        // Favorites category: always visible if has children (don't hide on search)
                        let cat_label: String = store_s.get::<String>(&cat_iter, 0);
                        let is_fav_cat = cat_label.starts_with('⭐');
                        let cat_visible = if is_fav_cat {
                            store_s.iter_has_child(&cat_iter)
                        } else {
                            any_visible || query.is_empty()
                        };
                        store_s.set(&cat_iter, &[(2, &cat_visible)]);
                    }
                    if !store_s.iter_next(&cat_iter) {
                        break;
                    }
                }
            }
            filter_s.refilter();
        });
    }

    // Row activated — load selected product
    {
        let state_c = Rc::clone(&state);
        let da_c = drawing_area.clone();
        let st_c = status.clone();
        let ar_c = Rc::clone(&anim_running);
        let at_c = Rc::clone(&anim_timer);
        let tl_c = timeline.clone();
        let su_c = Rc::clone(&slider_updating);
        let anim_btn_c = anim_btn.clone();
        let refresh_btn_c = refresh_btn.clone();
        let fav_btn_c = fav_btn.clone();
        let cfg_c = Rc::clone(&shared_config);
        let member_combo_c = member_combo.clone();
        let member_strings_c = member_strings.clone();
        let product_layers_c = product_layers.clone();
        let updating_controls_c = Rc::clone(&updating_refs_controls);
        let updating_favorite_c = Rc::clone(&updating_favorite);
        let legend_c = legend.clone();

        tree_view.connect_row_activated(move |tv, path, _col| {
            let model = tv.model().unwrap();
            let iter = model.iter(path).unwrap();
            let product_id: String = model.get::<String>(&iter, 1);
            let product_label: String = model.get::<String>(&iter, 0);
            if product_id.is_empty() {
                return;
            } // category row — ignore

            // Update fav button state
            let is_fav = cfg_c.borrow().model_favorites.contains(&product_id);
            updating_favorite_c.set(true);
            fav_btn_c.set_active(is_fav);
            updating_favorite_c.set(false);
            fav_btn_c.set_label(if is_fav { "★" } else { "☆" });
            fav_btn_c.set_sensitive(true);

            // Stop any running animation
            if ar_c.get() {
                ar_c.set(false);
                if let Some(id) = at_c.borrow_mut().take() {
                    id.remove();
                }
                refresh_btn_c.set_sensitive(true);
                anim_btn_c.set_sensitive(true);
                anim_btn_c.set_label("▶ Animate");
            }
            // Reset animation state
            {
                let mut st = state_c.borrow_mut();
                st.anim_frames.clear();
                st.anim_timestamps.clear();
                st.anim_index = 0;
                st.current_product_id = product_id.clone();
                st.current_product_label = product_label.clone();
                st.generation.fetch_add(1, Ordering::SeqCst);
                st.refs_prepared = None;
                if let Some(dates) = &st.refs_dates {
                    dates.queue_draw();
                }
                st.refs_data = None;
                st.refs_frames.clear();
                st.refs_cache_bytes = 0;
                st.refs_index = 0;
                st.refs_loading = false;
                st.current_pixbuf = None;
                st.zoom = 1.0;
                st.pan_x = 0.0;
                st.pan_y = 0.0;
            }
            su_c.set(true);
            tl_c.clear_marks();
            tl_c.set_range(0.0, 1.0);
            tl_c.set_value(0.0);
            tl_c.set_sensitive(false);
            su_c.set(false);

            let active_model = state_c.borrow().active_model.clone();
            let sector = state_c.borrow().ncep_sector.clone();
            legend_c.queue_draw();
            match active_model {
                ActiveModel::Refs => {
                    if let Some(product) = refs_products::product(&product_id) {
                        updating_controls_c.set(true);
                        state_c.borrow_mut().refs_options.layers =
                            product.layers.iter().map(|layer| layer.enabled).collect();
                        state_c.borrow_mut().refs_options.member = 0;
                        for (i, button) in product_layers_c.iter().enumerate() {
                            if let Some(layer) = product.layers.get(i) {
                                button.set_label(Some(layer.label));
                                button.set_active(layer.enabled);
                                button.set_visible(true);
                            } else {
                                button.set_visible(false);
                            }
                        }
                        member_combo_c.set_visible(product.member);
                        updating_controls_c.set(false);
                        prepare_refs(
                            Rc::clone(&state_c),
                            da_c.clone(),
                            st_c.clone(),
                            tl_c.clone(),
                            Rc::clone(&su_c),
                            member_combo_c.clone(),
                            member_strings_c.clone(),
                            Rc::clone(&updating_controls_c),
                            false,
                        );
                    }
                }
                ActiveModel::Ncep(m) => load_ncep_image(
                    m,
                    sector,
                    product_id.clone(),
                    0,
                    Rc::clone(&state_c),
                    da_c.clone(),
                    st_c.clone(),
                    vec![refresh_btn_c.clone(), anim_btn_c.clone()],
                ),
            }
        });
    }

    // ── Favorite toggle button ─────────────────────────────────────────────
    {
        let state_f = Rc::clone(&state);
        let store_f = store.clone();
        let filter_f = filter.clone();
        let fav_iter_f = Rc::clone(&fav_cat_iter);
        let cfg_f = Rc::clone(&shared_config);
        let tv_f = tree_view.clone();
        let fav_btn_c = fav_btn.clone();
        let updating_favorite_c = Rc::clone(&updating_favorite);

        fav_btn.connect_toggled(move |btn| {
            if updating_favorite_c.get() {
                return;
            }
            let product_id = state_f.borrow().current_product_id.clone();
            if product_id.is_empty() {
                return;
            }
            // Only apply favorites for REFS
            if state_f.borrow().active_model != ActiveModel::Refs {
                return;
            }
            let fi = match *fav_iter_f.borrow() {
                Some(fi) => fi,
                None => return,
            };
            let product_label = state_f.borrow().current_product_label.clone();

            let is_now_fav = btn.is_active();
            btn.set_label(if is_now_fav { "★" } else { "☆" });

            let mut cfg = cfg_f.borrow_mut();
            if is_now_fav {
                // Add to config favorites list
                if !cfg.model_favorites.contains(&product_id) {
                    cfg.model_favorites.push(product_id.clone());
                    // Add to favorites section in tree
                    let new_iter = store_f.append(Some(&fi));
                    store_f.set(
                        &new_iter,
                        &[
                            (0, &product_label.as_str()),
                            (1, &product_id.as_str()),
                            (2, &true),
                        ],
                    );
                    // Make favorites category visible
                    store_f.set(&fi, &[(2, &true)]);
                    filter_f.refilter();
                    tv_f.expand_all();
                }
            } else {
                // Remove from config
                cfg.model_favorites.retain(|id| id != &product_id);
                // Remove from favorites section in tree
                if let Some(child) = store_f.iter_children(Some(&fi)) {
                    loop {
                        let id: String = store_f.get::<String>(&child, 1);
                        if id == product_id {
                            store_f.remove(&child);
                            break;
                        }
                        if !store_f.iter_next(&child) {
                            break;
                        }
                    }
                }
                // Hide favorites category if now empty
                let has_favs = store_f.iter_has_child(&fi);
                store_f.set(&fi, &[(2, &has_favs)]);
                filter_f.refilter();
            }
            drop(cfg);
            let _ = fav_btn_c.is_active(); // suppress unused warning
        });
    }

    tree_scroll.set_child(Some(&tree_view));
    right_box.append(&tree_scroll);
    paned.set_end_child(Some(&right_box));

    outer.append(&paned);

    // ── Model type combo handler ───────────────────────────────────────────────
    {
        let store_m = store.clone();
        let filter_m = filter.clone();
        let tv_m = tree_view.clone();
        let state_m = Rc::clone(&state);
        let fav_iter_m = Rc::clone(&fav_cat_iter);
        let cfg_m = Rc::clone(&shared_config);
        let sector_combo_m = sector_combo.clone();
        let fav_btn_m = fav_btn.clone();
        let ar_m = Rc::clone(&anim_running);
        let at_m = Rc::clone(&anim_timer);
        let anim_btn_m = anim_btn.clone();
        let refs_controls_m = refs_controls.clone();
        let da_m = drawing_area.clone();
        let status_m = status.clone();
        let legend_m = legend.clone();
        let timeline_m = timeline.clone();
        let refresh_btn_m = refresh_btn.clone();

        let sector_strings_m = sector_strings.clone();
        let updating_sector_m = Rc::clone(&updating_sector);

        model_combo.connect_selected_notify(move |combo| {
            let id = MODEL_IDS
                .get(combo.selected() as usize)
                .copied()
                .unwrap_or("refs");
            // Stop any running animation
            if ar_m.get() {
                ar_m.set(false);
                if let Some(src) = at_m.borrow_mut().take() {
                    src.remove();
                }
                anim_btn_m.set_label("▶ Animate");
            }

            let new_model = match id {
                "gfs" => ActiveModel::Ncep(ncep::NcepModel::Gfs),
                "nam" => ActiveModel::Ncep(ncep::NcepModel::Nam),
                "rap" => ActiveModel::Ncep(ncep::NcepModel::Rap),
                "hrrr" => ActiveModel::Ncep(ncep::NcepModel::Hrrr),
                _ => ActiveModel::Refs,
            };
            refs_controls_m.set_visible(matches!(new_model, ActiveModel::Refs));
            fav_btn_m.set_sensitive(false);
            refresh_btn_m.set_sensitive(true);
            anim_btn_m.set_sensitive(true);

            // Update sector combo
            let sectors: Vec<&str> = match &new_model {
                ActiveModel::Refs => {
                    sector_combo_m.set_visible(false);
                    fav_btn_m.set_visible(true);
                    vec![]
                }
                ActiveModel::Ncep(m) => {
                    sector_combo_m.set_visible(true);
                    fav_btn_m.set_visible(false);
                    m.sectors().to_vec()
                }
            };
            let previous_sector = state_m.borrow().ncep_sector.clone();
            let selected_sector =
                if sectors.is_empty() || sectors.contains(&previous_sector.as_str()) {
                    previous_sector
                } else {
                    sectors
                        .iter()
                        .find(|&&s| s == "CONUS")
                        .unwrap_or(&sectors[0])
                        .to_string()
                };
            if !sectors.is_empty() {
                // Rebuild sector combo via the shared StringList
                updating_sector_m.set(true);
                sector_strings_m.splice(0, sector_strings_m.n_items(), &sectors);
                let selected = sectors
                    .iter()
                    .position(|&s| s == selected_sector)
                    .unwrap_or(0);
                sector_combo_m.set_selected(selected as u32);
                updating_sector_m.set(false);
            }

            // Update state
            {
                let mut st = state_m.borrow_mut();
                st.generation.fetch_add(1, Ordering::SeqCst);
                st.active_model = new_model.clone();
                st.ncep_sector = selected_sector;
                st.ncep_run = String::new();
                st.current_product_id = String::new();
                st.current_product_label = String::new();
                st.current_pixbuf = None;
                st.anim_frames.clear();
                st.anim_timestamps.clear();
                st.anim_index = 0;
                st.refs_prepared = None;
                if let Some(dates) = &st.refs_dates {
                    dates.queue_draw();
                }
                st.refs_data = None;
                st.refs_frames.clear();
                st.refs_cache_bytes = 0;
                st.refs_loading = false;
            }
            timeline_m.set_sensitive(false);
            timeline_m.clear_marks();
            da_m.queue_draw();
            legend_m.queue_draw();
            status_m.set_text("Select a product from the list →");

            // Repopulate tree
            store_m.clear();
            match &new_model {
                ActiveModel::Refs => {
                    // Restore favorites
                    let fi = store_m.append(None);
                    store_m.set(&fi, &[(0, &"⭐ Favorites"), (1, &""), (2, &true)]);
                    let favs = cfg_m.borrow().model_favorites.clone();
                    let categories = refs_products::CATEGORIES;
                    for fav_id in &favs {
                        'outer: for cat in categories {
                            for prod in cat.products {
                                if prod.id == fav_id.as_str() {
                                    let iter = store_m.append(Some(&fi));
                                    store_m
                                        .set(&iter, &[(0, &prod.label), (1, &prod.id), (2, &true)]);
                                    break 'outer;
                                }
                            }
                        }
                    }
                    let fav_vis = store_m.iter_has_child(&fi);
                    store_m.set(&fi, &[(2, &fav_vis)]);
                    *fav_iter_m.borrow_mut() = Some(fi);
                    // All REFS categories
                    for cat in refs_products::CATEGORIES {
                        let cat_iter = store_m.append(None);
                        store_m.set(&cat_iter, &[(0, &cat.name), (1, &""), (2, &true)]);
                        for prod in cat.products {
                            let iter = store_m.append(Some(&cat_iter));
                            store_m.set(&iter, &[(0, &prod.label), (1, &prod.id), (2, &true)]);
                        }
                    }
                }
                ActiveModel::Ncep(m) => {
                    *fav_iter_m.borrow_mut() = None;
                    for cat in m.categories() {
                        let cat_iter = store_m.append(None);
                        store_m.set(&cat_iter, &[(0, &cat.name), (1, &""), (2, &true)]);
                        for prod in cat.products {
                            let iter = store_m.append(Some(&cat_iter));
                            store_m.set(&iter, &[(0, &prod.label), (1, &prod.id), (2, &true)]);
                        }
                    }
                }
            }
            filter_m.refilter();
            tv_m.expand_all();
        });
    }

    // ── Sector combo handler ──────────────────────────────────────────────────
    {
        let state_s = Rc::clone(&state);
        let sector_strings_s = sector_strings.clone();
        let da_s = drawing_area.clone();
        let status_s = status.clone();
        let refresh_s = refresh_btn.clone();
        let anim_s = anim_btn.clone();
        let running_s = Rc::clone(&anim_running);
        let timer_s = Rc::clone(&anim_timer);
        let updating_sector_s = Rc::clone(&updating_sector);
        sector_combo.connect_selected_notify(move |combo| {
            if updating_sector_s.get() {
                return;
            }
            if let Some(obj) = sector_strings_s.string(combo.selected()) {
                let sector = obj.as_str().to_string();
                let mut st = state_s.borrow_mut();
                if st.ncep_sector != sector {
                    st.generation.fetch_add(1, Ordering::SeqCst);
                    st.ncep_sector = sector.clone();
                    st.ncep_run = String::new(); // invalidate cached run
                    st.anim_frames.clear();
                    st.anim_timestamps.clear();
                    st.current_pixbuf = None;
                    let model = st.active_model.clone();
                    let product = st.current_product_id.clone();
                    drop(st);
                    if running_s.replace(false) {
                        if let Some(id) = timer_s.borrow_mut().take() {
                            id.remove();
                        }
                        anim_s.set_label("▶ Animate");
                    }
                    refresh_s.set_sensitive(true);
                    anim_s.set_sensitive(true);
                    if let ActiveModel::Ncep(model) = model {
                        if !product.is_empty() {
                            load_ncep_image(
                                model,
                                sector,
                                product,
                                0,
                                Rc::clone(&state_s),
                                da_s.clone(),
                                status_s.clone(),
                                vec![refresh_s.clone(), anim_s.clone()],
                            );
                        }
                    }
                }
            }
        });
    }

    // Restore saved model type — fires connect_selected_notify which repopulates tree + sector combo
    if let Some(pos) = MODEL_IDS.iter().position(|&id| id == saved_model_type) {
        model_combo.set_selected(pos as u32);
    }
    // Restore saved sector after the model combo has repopulated the sector combo
    if saved_model_type != "refs" {
        let n = sector_strings.n_items();
        let saved = saved_sector.as_str();
        let pos = (0..n)
            .find(|&i| sector_strings.string(i).is_some_and(|s| s == saved))
            .unwrap_or(0);
        sector_combo.set_selected(pos);
    }

    // Save model type + sector when combos change (persist in config)
    {
        let cfg_persist = Rc::clone(&shared_config);
        let state_persist = Rc::clone(&state);
        model_combo.connect_selected_notify(move |_| {
            let st = state_persist.borrow();
            let type_str = match &st.active_model {
                ActiveModel::Refs => "refs",
                ActiveModel::Ncep(m) => m.short(),
            };
            let mut cfg = cfg_persist.borrow_mut();
            cfg.ncep_model_type = type_str.to_string();
            cfg.ncep_sector = st.ncep_sector.clone();
        });
    }
    {
        let cfg_persist = Rc::clone(&shared_config);
        let state_persist = Rc::clone(&state);
        let updating_sector_persist = Rc::clone(&updating_sector);
        sector_combo.connect_selected_notify(move |_| {
            if updating_sector_persist.get() {
                return;
            }
            cfg_persist.borrow_mut().ncep_sector = state_persist.borrow().ncep_sector.clone();
        });
    }

    // REFS layer and member changes retain the selected cycle and forecast time.
    {
        let state_c = Rc::clone(&state);
        let da_c = drawing_area.clone();
        let status_c = status.clone();
        let timeline_c = timeline.clone();
        let slider_c = Rc::clone(&slider_updating);
        let member_c = member_combo.clone();
        let members_c = member_strings.clone();
        let updating_c = Rc::clone(&updating_refs_controls);
        let layers_c = product_layers.clone();
        let terrain_c = terrain_button.clone();
        let roads_c = roads_button.clone();
        let cwa_c = cwa_button.clone();
        let artcc_c = artcc_button.clone();
        let convective_c = convective_button.clone();
        let fire_c = fire_button.clone();
        let running_c = Rc::clone(&anim_running);
        let timer_c = Rc::clone(&anim_timer);
        let anim_c = anim_btn.clone();
        let reload: Rc<dyn Fn()> = Rc::new(move || {
            if updating_c.get() || state_c.borrow().active_model != ActiveModel::Refs {
                return;
            }
            if refs_products::product(&state_c.borrow().current_product_id).is_none() {
                return;
            }
            if running_c.replace(false) {
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }
                anim_c.set_label("▶ Animate");
            }
            {
                let mut st = state_c.borrow_mut();
                let options = &mut st.refs_options;
                options.member = member_c.selected() as usize;
                if member_c.selected() == gtk4::INVALID_LIST_POSITION {
                    options.member = 0;
                }
                options.layers = layers_c.iter().map(|b| b.is_active()).collect();
                options.terrain = terrain_c.is_active();
                options.roads = roads_c.is_active();
                options.cwa = cwa_c.is_active();
                options.artcc = artcc_c.is_active();
                options.convective = convective_c.is_active();
                options.fire = fire_c.is_active();
            }
            prepare_refs(
                Rc::clone(&state_c),
                da_c.clone(),
                status_c.clone(),
                timeline_c.clone(),
                Rc::clone(&slider_c),
                member_c.clone(),
                members_c.clone(),
                Rc::clone(&updating_c),
                false,
            );
        });
        for button in product_layers.iter().chain([
            &terrain_button,
            &roads_button,
            &cwa_button,
            &artcc_button,
            &convective_button,
            &fire_button,
        ]) {
            let reload = Rc::clone(&reload);
            button.connect_toggled(move |_| reload());
        }
        let reload = Rc::clone(&reload);
        member_combo.connect_selected_notify(move |_| reload());
    }

    // ── Animate / pause button ────────────────────────────────────────────────
    {
        let state_a = Rc::clone(&state);
        let da_a = drawing_area.clone();
        let st_a = status.clone();
        let ar_a = Rc::clone(&anim_running);
        let at_a = Rc::clone(&anim_timer);
        let anim_btn_c = anim_btn.clone();
        let tl_a = timeline.clone();
        let su_a = Rc::clone(&slider_updating);
        let refresh_btn_a = refresh_btn.clone();

        anim_btn.connect_clicked(move |_| {
            if ar_a.get() {
                // Pause
                ar_a.set(false);
                if let Some(id) = at_a.borrow_mut().take() {
                    id.remove();
                }
                anim_btn_c.set_label("▶ Animate");
            } else if !state_a.borrow().anim_frames.is_empty() {
                // Resume
                ar_a.set(true);
                anim_btn_c.set_label("⏸ Pause");
                start_model_timer(
                    Rc::clone(&state_a),
                    da_a.clone(),
                    Rc::clone(&ar_a),
                    Rc::clone(&at_a),
                    tl_a.clone(),
                    Rc::clone(&su_a),
                );
            } else {
                // Fetch all frames
                let product_id = state_a.borrow().current_product_id.clone();
                if product_id.is_empty() {
                    return;
                }
                ar_a.set(true);
                anim_btn_c.set_label("⏸ Pause");
                let active_model = state_a.borrow().active_model.clone();
                let sector = state_a.borrow().ncep_sector.clone();
                match active_model {
                    ActiveModel::Refs => {
                        if state_a.borrow().refs_prepared.is_some() {
                            start_refs_timer(
                                Rc::clone(&state_a),
                                Rc::clone(&ar_a),
                                Rc::clone(&at_a),
                                tl_a.clone(),
                            );
                        } else {
                            ar_a.set(false);
                            anim_btn_c.set_label("▶ Animate");
                        }
                    }
                    ActiveModel::Ncep(m) => fetch_ncep_animation(
                        m,
                        sector,
                        product_id,
                        Rc::clone(&state_a),
                        da_a.clone(),
                        st_a.clone(),
                        Rc::clone(&ar_a),
                        Rc::clone(&at_a),
                        tl_a.clone(),
                        Rc::clone(&su_a),
                        anim_btn_c.clone(),
                        refresh_btn_a.clone(),
                    ),
                }
            }
        });
    }

    // ── Refresh button ────────────────────────────────────────────────────────
    {
        let state_r = Rc::clone(&state);
        let da_r = drawing_area.clone();
        let st_r = status.clone();
        let ar_r = Rc::clone(&anim_running);
        let at_r = Rc::clone(&anim_timer);
        let tl_r = timeline.clone();
        let su_r = Rc::clone(&slider_updating);
        let anim_btn_r = anim_btn.clone();
        let refresh_btn_c = refresh_btn.clone();
        let member_combo_r = member_combo.clone();
        let member_strings_r = member_strings.clone();
        let updating_controls_r = Rc::clone(&updating_refs_controls);

        refresh_btn.connect_clicked(move |_| {
            // Stop animation, clear cached frames, reload F+000
            if ar_r.get() {
                ar_r.set(false);
                if let Some(id) = at_r.borrow_mut().take() {
                    id.remove();
                }
                anim_btn_r.set_label("▶ Animate");
            }
            {
                let mut st = state_r.borrow_mut();
                st.anim_frames.clear();
                st.anim_timestamps.clear();
                st.anim_index = 0;
            }
            su_r.set(true);
            tl_r.set_range(0.0, 1.0);
            tl_r.set_value(0.0);
            tl_r.set_sensitive(false);
            su_r.set(false);

            let product_id = state_r.borrow().current_product_id.clone();
            if !product_id.is_empty() {
                let active_model = state_r.borrow().active_model.clone();
                let sector = state_r.borrow().ncep_sector.clone();
                match active_model {
                    ActiveModel::Refs => prepare_refs(
                        Rc::clone(&state_r),
                        da_r.clone(),
                        st_r.clone(),
                        tl_r.clone(),
                        Rc::clone(&su_r),
                        member_combo_r.clone(),
                        member_strings_r.clone(),
                        Rc::clone(&updating_controls_r),
                        true,
                    ),
                    ActiveModel::Ncep(m) => load_ncep_image(
                        m,
                        sector,
                        product_id,
                        0,
                        Rc::clone(&state_r),
                        da_r.clone(),
                        st_r.clone(),
                        vec![refresh_btn_c.clone(), anim_btn_r.clone()],
                    ),
                }
            }
        });
    }

    outer
}

// ── Zoom helper ───────────────────────────────────────────────────────────────

fn zoom_model_around(
    st: &mut ModelState,
    (wx, wy): (f64, f64),
    factor: f64,
    widget_w: f64,
    widget_h: f64,
) {
    if let Some(pb) = &st.current_pixbuf {
        let img_w = pb.width() as f64;
        let img_h = pb.height() as f64;
        let fit = (widget_w / img_w).min(widget_h / img_h);
        let total = fit * st.zoom;
        let img_x = (wx - widget_w / 2.0) / total + img_w / 2.0 + st.pan_x;
        let img_y = (wy - widget_h / 2.0) / total + img_h / 2.0 + st.pan_y;
        st.zoom = (st.zoom * factor).clamp(0.1, 20.0);
        let new_total = fit * st.zoom;
        st.pan_x = img_x - img_w / 2.0 - (wx - widget_w / 2.0) / new_total;
        st.pan_y = img_y - img_h / 2.0 - (wy - widget_h / 2.0) / new_total;
    } else {
        st.zoom = (st.zoom * factor).clamp(0.1, 20.0);
    }
}

fn refs_timeline_labels<Tz: chrono::TimeZone>(
    times: &[chrono::DateTime<chrono::Utc>],
    timezone: &Tz,
) -> (Vec<String>, Vec<(usize, String)>) {
    let mut previous_date = None;
    let mut hours = Vec::with_capacity(times.len());
    let mut dates = Vec::new();
    for (index, time) in times.iter().enumerate() {
        let local = time.with_timezone(timezone);
        let date = local.date_naive();
        let clock = local.time();
        hours.push(if clock.minute() == 0 {
            clock.format("%H").to_string()
        } else {
            clock.format("%H:%M").to_string()
        });
        if previous_date != Some(date) {
            dates.push((index, date.format("%a %m/%d").to_string()));
        }
        previous_date = Some(date);
    }
    (hours, dates)
}

fn refs_date_positions(measurements: &[(f64, f64, f64)], width: f64) -> Vec<Option<f64>> {
    let mut positions: Vec<_> = measurements
        .iter()
        .map(|(center, text_width, _)| {
            Some((center - text_width / 2.0).clamp(0.0, (width - text_width).max(0.0)))
        })
        .collect();
    if positions.len() > 1
        && positions[0].unwrap() + measurements[0].1 + 4.0 > positions[1].unwrap()
    {
        positions[0] = None;
    }
    let mut right = 0.0;
    for (position, (_, text_width, _)) in positions.iter_mut().zip(measurements) {
        if let Some(left) = *position {
            if left < right {
                *position = None;
            } else {
                right = left + text_width + 4.0;
            }
        }
    }
    positions
}

#[allow(clippy::too_many_arguments)]
fn prepare_refs(
    state: Rc<RefCell<ModelState>>,
    da: DrawingArea,
    status: Label,
    timeline: Scale,
    slider_updating: Rc<Cell<bool>>,
    member_combo: DropDown,
    member_strings: StringList,
    updating_controls: Rc<Cell<bool>>,
    refresh: bool,
) {
    let (product, options, run, index, generation, gate) = {
        let mut st = state.borrow_mut();
        let Some(product) = refs_products::product(&st.current_product_id) else {
            return;
        };
        let id = st.generation.fetch_add(1, Ordering::SeqCst) + 1;
        st.refs_loading = true;
        st.refs_prepared = None;
        if let Some(dates) = &st.refs_dates {
            dates.queue_draw();
        }
        st.refs_data = None;
        st.refs_frames.clear();
        st.refs_cache_bytes = 0;
        st.current_pixbuf = None;
        (
            product,
            st.refs_options.clone(),
            st.refs_run.clone(),
            st.refs_index,
            (Arc::clone(&st.generation), id),
            Arc::clone(&st.load_gate),
        )
    };
    da.queue_draw();
    timeline.clear_marks();
    status.set_text(&format!("Loading {}…", product.label));
    let generation_task = Arc::clone(&generation.0);
    runtime::spawn(
        async move {
            let _permit = gate.acquire_owned().await.ok()?;
            if generation_task.load(Ordering::SeqCst) != generation.1 {
                return None;
            }
            Some(
                async {
                    let prepared =
                        Arc::new(refs_render::Prepared::new(product, options, run, refresh).await?);
                    anyhow::ensure!(prepared.times > 0, "REFS field has no forecast times");
                    let index = index.min(prepared.times - 1);
                    let frame = prepared.frame(index).await;
                    Ok::<_, anyhow::Error>((prepared, index, frame))
                }
                .await,
            )
        },
        move |result| {
            if generation.0.load(Ordering::SeqCst) != generation.1 {
                return;
            }
            state.borrow_mut().refs_loading = false;
            match result {
                Some(Ok((prepared, index, frame))) => {
                    updating_controls.set(true);
                    let names: Vec<&str> = prepared.members.iter().map(String::as_str).collect();
                    member_strings.splice(0, member_strings.n_items(), &names);
                    member_combo.set_selected(prepared.options.member as u32);
                    member_combo.set_visible(product.member);
                    updating_controls.set(false);
                    slider_updating.set(true);
                    timeline.set_range(0.0, prepared.times.saturating_sub(1) as f64);
                    if prepared.valid_times.len() == prepared.times {
                        for (index, text) in
                            refs_timeline_labels(&prepared.valid_times, &chrono::Local)
                                .0
                                .iter()
                                .enumerate()
                        {
                            timeline.add_mark(index as f64, gtk4::PositionType::Bottom, Some(text));
                        }
                    }
                    timeline.set_value(index as f64);
                    timeline.set_sensitive(prepared.times > 1);
                    slider_updating.set(false);
                    {
                        let mut st = state.borrow_mut();
                        st.refs_run = Some(prepared.run());
                        st.refs_index = index;
                        st.refs_prepared = Some(Arc::clone(&prepared));
                        if let Some(dates) = &st.refs_dates {
                            dates.queue_draw();
                        }
                        st.refs_frames = vec![None; prepared.times];
                    }
                    match frame {
                        Ok(frame) => show_refs_frame(&state, &da, &status, &prepared, frame),
                        Err(error) => {
                            status.set_text(&format!("REFS frame unavailable: {error:#}"))
                        }
                    }
                }
                Some(Err(error)) => status.set_text(&format!("REFS unavailable: {error:#}")),
                None => {}
            }
        },
    );
}

fn load_refs_frame(state: Rc<RefCell<ModelState>>, da: DrawingArea, status: Label) {
    let cached = {
        let mut st = state.borrow_mut();
        let cached = st.refs_frames.get(st.refs_index).and_then(Clone::clone);
        if cached.is_some() {
            st.generation.fetch_add(1, Ordering::SeqCst);
            st.refs_loading = false;
        }
        cached
    };
    if let Some(frame) = cached {
        display_refs_frame(&state, &da, &status, frame);
        return;
    }
    let (prepared, index, generation, gate) = {
        let mut st = state.borrow_mut();
        let Some(prepared) = st.refs_prepared.clone() else {
            return;
        };
        let id = st.generation.fetch_add(1, Ordering::SeqCst) + 1;
        st.refs_loading = true;
        (
            prepared,
            st.refs_index,
            (Arc::clone(&st.generation), id),
            Arc::clone(&st.load_gate),
        )
    };
    status.set_text(&format!("Loading REFS frame {}…", index + 1));
    let task_prepared = Arc::clone(&prepared);
    let generation_task = Arc::clone(&generation.0);
    runtime::spawn(
        async move {
            let _permit = gate.acquire_owned().await.ok()?;
            if generation_task.load(Ordering::SeqCst) != generation.1 {
                return None;
            }
            Some(task_prepared.frame(index).await)
        },
        move |result| {
            if generation.0.load(Ordering::SeqCst) != generation.1 {
                return;
            }
            state.borrow_mut().refs_loading = false;
            match result {
                Some(Ok(frame)) => show_refs_frame(&state, &da, &status, &prepared, frame),
                Some(Err(error)) => {
                    let mut st = state.borrow_mut();
                    st.current_pixbuf = None;
                    st.refs_data = None;
                    drop(st);
                    da.queue_draw();
                    status.set_text(&format!("REFS frame unavailable: {error:#}"));
                }
                None => {}
            }
        },
    );
}

fn show_refs_frame(
    state: &Rc<RefCell<ModelState>>,
    da: &DrawingArea,
    status: &Label,
    prepared: &refs_render::Prepared,
    frame: refs_render::Frame,
) {
    let valid = frame.data.valid_time;
    let init = frame.data.initialization;
    let image = frame.image;
    let bytes = glib::Bytes::from_owned(image.data);
    let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
        &bytes,
        gdk_pixbuf::Colorspace::Rgb,
        true,
        8,
        image.width as i32,
        image.height as i32,
        image.width as i32 * 4,
    );
    let warnings = if frame.warnings.is_empty() {
        String::new()
    } else {
        format!(" | {}", frame.warnings.join("; "))
    };
    let age = chrono::Utc::now().signed_duration_since(init);
    let cycle_status = if age > chrono::Duration::hours(12) {
        " | stale cycle"
    } else if age < chrono::Duration::hours(6) {
        " | recent cycle may be incomplete"
    } else {
        ""
    };
    let text = format!(
        "{} | Init {} UTC | F+{:03} | Valid {} UTC ({} local) | {} arrays{}{}",
        prepared.source_name(),
        init.format("%m/%d %H:%M"),
        valid.signed_duration_since(init).num_hours(),
        valid.format("%m/%d %H:%M"),
        valid.with_timezone(&chrono::Local).format("%m/%d %H:%M"),
        prepared.array_count(),
        cycle_status,
        warnings
    );
    let bytes = image.width as usize * image.height as usize * 4
        + frame.data.values.len() * std::mem::size_of::<f32>();
    let frame = Rc::new(CachedRefsFrame {
        pixbuf,
        data: frame.data,
        status: text,
    });
    {
        let mut st = state.borrow_mut();
        let index = st.refs_index;
        if st.refs_cache_bytes.saturating_add(bytes) <= REFS_FRAME_CACHE_BYTES
            && st.refs_frames.get(index).is_some_and(Option::is_none)
        {
            st.refs_frames[index] = Some(Rc::clone(&frame));
            st.refs_cache_bytes += bytes;
        }
    }
    display_refs_frame(state, da, status, frame);
}

fn display_refs_frame(
    state: &Rc<RefCell<ModelState>>,
    da: &DrawingArea,
    status: &Label,
    frame: Rc<CachedRefsFrame>,
) {
    let mut st = state.borrow_mut();
    st.current_pixbuf = Some(frame.pixbuf.clone());
    st.run_init_time = Some(frame.data.initialization);
    status.set_text(&frame.status);
    st.refs_data = Some(frame);
    drop(st);
    da.queue_draw();
}

// ── Image loading ─────────────────────────────────────────────────────────────

fn start_refs_timer(
    state: Rc<RefCell<ModelState>>,
    running: Rc<Cell<bool>>,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
    timeline: Scale,
) {
    let id = glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
        if !running.get() {
            return glib::ControlFlow::Break;
        }
        let st = state.borrow();
        if st.active_model != ActiveModel::Refs {
            return glib::ControlFlow::Break;
        }
        let Some(prepared) = &st.refs_prepared else {
            return glib::ControlFlow::Continue;
        };
        if st.refs_loading || prepared.times < 2 {
            return glib::ControlFlow::Continue;
        }
        let next = (st.refs_index + 1) % prepared.times;
        drop(st);
        timeline.set_value(next as f64);
        glib::ControlFlow::Continue
    });
    *timer.borrow_mut() = Some(id);
}

fn start_model_timer(
    state: Rc<RefCell<ModelState>>,
    da: DrawingArea,
    running: Rc<Cell<bool>>,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
    timeline: Scale,
    slider_updating: Rc<Cell<bool>>,
) {
    let id = glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
        if !running.get() {
            return glib::ControlFlow::Break;
        }
        let mut st = state.borrow_mut();
        if st.anim_frames.is_empty() {
            return glib::ControlFlow::Break;
        }
        st.anim_index = (st.anim_index + 1) % st.anim_frames.len();
        let i = st.anim_index;
        st.current_pixbuf = Some(st.anim_frames[i].clone());
        drop(st);
        slider_updating.set(true);
        timeline.set_value(i as f64);
        slider_updating.set(false);
        da.queue_draw();
        glib::ControlFlow::Continue
    });
    *timer.borrow_mut() = Some(id);
}

fn parse_ncep_run_time(run: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let digits: String = run.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 10 {
        return None;
    }
    let run10 = &digits[..10];
    let date = chrono::NaiveDate::parse_from_str(&run10[..8], "%Y%m%d").ok()?;
    let hour: u32 = run10[8..10].parse().ok()?;
    let naive = date.and_hms_opt(hour, 0, 0)?;
    Some(chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(
        naive,
        chrono::Utc,
    ))
}

fn bytes_to_pixbuf(bytes: &[u8]) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

// ── NCEP model image loading ──────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn load_ncep_image(
    model: ncep::NcepModel,
    sector: String,
    product_id: String,
    hour: u16,
    state: Rc<RefCell<ModelState>>,
    da: DrawingArea,
    status: Label,
    btns: Vec<Button>,
) {
    let generation = {
        let st = state.borrow();
        (
            Arc::clone(&st.generation),
            st.generation.fetch_add(1, Ordering::SeqCst) + 1,
        )
    };
    for b in &btns {
        b.set_sensitive(false);
    }
    status.set_text(&format!(
        "Loading {} {} F+{hour:03}...",
        model.label(),
        product_id
    ));

    // Grab cached run time (may be empty)
    let cached_run = state.borrow().ncep_run.clone();

    runtime::spawn(
        async move {
            let client = meso_data::http::wx_client();
            let run = if cached_run.is_empty() {
                ncep::fetch_latest_run(&client, &model, &sector, &product_id).await?
            } else {
                cached_run
            };
            let bytes =
                ncep::fetch_frame(&client, &model, &run, &sector, &product_id, hour).await?;
            Ok::<_, anyhow::Error>((bytes, run))
        },
        move |result| {
            if generation.0.load(Ordering::SeqCst) != generation.1 {
                return;
            }
            for b in &btns {
                b.set_sensitive(true);
            }
            match result {
                Ok((bytes, run)) => {
                    if let Some(pb) = bytes_to_pixbuf(&bytes) {
                        let mut st = state.borrow_mut();
                        st.ncep_run = run;
                        st.current_pixbuf = Some(pb);
                        drop(st);
                        da.queue_draw();
                        status.set_text("Ready");
                    } else {
                        status.set_text("Failed to decode image");
                    }
                }
                Err(e) => status.set_text(&format!("Error: {e}")),
            }
        },
    );
}

// ── NCEP animation ────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn fetch_ncep_animation(
    model: ncep::NcepModel,
    sector: String,
    product_id: String,
    state: Rc<RefCell<ModelState>>,
    da: DrawingArea,
    status: Label,
    running: Rc<Cell<bool>>,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
    timeline: Scale,
    slider_updating: Rc<Cell<bool>>,
    anim_btn: Button,
    refresh_btn: Button,
) {
    let generation = {
        let st = state.borrow();
        (
            Arc::clone(&st.generation),
            st.generation.fetch_add(1, Ordering::SeqCst) + 1,
        )
    };
    anim_btn.set_sensitive(false);
    refresh_btn.set_sensitive(false);

    let progress: runtime::ProgressSlot = Arc::new(Mutex::new(None));
    let stop_progress = Rc::new(Cell::new(false));
    {
        let done = Rc::clone(&stop_progress);
        let progress = Arc::clone(&progress);
        let status = status.clone();
        let current = Arc::clone(&generation.0);
        let expected = generation.1;
        glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
            if done.get() || current.load(Ordering::SeqCst) != expected {
                return glib::ControlFlow::Break;
            }
            if let Ok(mut slot) = progress.try_lock() {
                if let Some(message) = slot.take() {
                    status.set_text(&message);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    let cached_run = state.borrow().ncep_run.clone();
    let hours = model.forecast_hours();
    let model_label = model.label().to_string();

    let progress_c = Arc::clone(&progress);
    let generation_task = Arc::clone(&generation.0);
    let expected = generation.1;
    runtime::spawn(
        async move {
            let client = meso_data::http::wx_client();
            let run = if cached_run.is_empty() {
                ncep::fetch_latest_run(&client, &model, &sector, &product_id).await?
            } else {
                cached_run
            };
            let total = hours.len();
            let mut frames: Vec<(u16, Vec<u8>)> = Vec::new();
            let mut skipped: usize = 0;
            for (i, &hour) in hours.iter().enumerate() {
                if generation_task.load(Ordering::SeqCst) != expected {
                    anyhow::bail!("superseded NCEP request");
                }
                if let Ok(mut g) = progress_c.lock() {
                    *g = Some(format!("Fetching frame {}/{total} (F+{hour:03})…", i + 1));
                }
                match ncep::fetch_frame(&client, &model, &run, &sector, &product_id, hour).await {
                    Ok(bytes) => frames.push((hour, bytes)),
                    Err(_) => skipped += 1,
                }
            }
            Ok::<_, anyhow::Error>((frames, run, skipped))
        },
        move |result| {
            stop_progress.set(true);
            if generation.0.load(Ordering::SeqCst) != generation.1 {
                return;
            }
            anim_btn.set_sensitive(true);
            refresh_btn.set_sensitive(true);
            match result {
                Ok((frames, run, skipped)) => {
                    let run_init = parse_ncep_run_time(&run);
                    let (pixbufs, timestamps): (Vec<_>, Vec<_>) = frames
                        .iter()
                        .filter_map(|(h, bytes)| {
                            bytes_to_pixbuf(bytes).map(|pixbuf| {
                                let timestamp = if let Some(init) = run_init {
                                    let valid = init + chrono::Duration::hours(*h as i64);
                                    valid
                                        .with_timezone(&chrono::Local)
                                        .format("%m/%d %H:%M")
                                        .to_string()
                                } else {
                                    format!("F+{h:03}")
                                };
                                (pixbuf, timestamp)
                            })
                        })
                        .unzip();
                    if pixbufs.is_empty() {
                        status.set_text("Animation: no frames available");
                        running.set(false);
                        return;
                    }
                    let n = pixbufs.len();
                    {
                        let mut st = state.borrow_mut();
                        st.ncep_run = run;
                        st.run_init_time = run_init;
                        st.anim_frames = pixbufs;
                        st.anim_timestamps = timestamps;
                        st.anim_index = 0;
                        st.current_pixbuf = Some(st.anim_frames[0].clone());
                    }
                    slider_updating.set(true);
                    timeline.set_range(0.0, (n - 1) as f64);
                    timeline.set_value(0.0);
                    timeline.set_sensitive(true);
                    slider_updating.set(false);
                    if skipped > 0 {
                        status.set_text(&format!(
                            "Animating {n} frames | {model_label} | skipped {skipped}"
                        ));
                    } else {
                        status.set_text(&format!("Animating {n} frames | {model_label}"));
                    }
                    start_model_timer(
                        Rc::clone(&state),
                        da.clone(),
                        Rc::clone(&running),
                        Rc::clone(&timer),
                        timeline.clone(),
                        Rc::clone(&slider_updating),
                    );
                }

                Err(e) => {
                    status.set_text(&format!("Anim error: {e}"));
                    running.set(false);
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_timeline_uses_local_dates_and_frame_times() {
        let times = [
            "2026-12-14T03:00:00Z",
            "2026-12-14T04:30:00Z",
            "2026-12-14T05:00:00Z",
        ]
        .map(|s| s.parse().unwrap());
        let timezone = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(
            refs_timeline_labels(&times, &timezone),
            (
                vec!["22".into(), "23:30".into(), "00".into()],
                vec![(0, "Sun 12/13".into()), (2, "Mon 12/14".into())]
            )
        );
    }

    #[test]
    fn refs_dates_skip_a_crowded_first_day_and_stay_inside_the_timeline() {
        assert_eq!(
            refs_date_positions(&[(0.0, 70.0, 0.0), (50.0, 70.0, 0.0)], 200.0),
            [None, Some(15.0)]
        );
        assert_eq!(
            refs_date_positions(&[(0.0, 70.0, 0.0), (120.0, 70.0, 0.0)], 200.0),
            [Some(0.0), Some(85.0)]
        );
        assert_eq!(
            refs_date_positions(&[(200.0, 70.0, 0.0)], 200.0),
            [Some(130.0)]
        );
    }

    fn descendants(root: &gtk4::Widget) -> Vec<gtk4::Widget> {
        let mut result = vec![root.clone()];
        let mut child = root.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            result.extend(descendants(&widget));
        }
        result
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn refs_hours_align_with_ticks_across_a_date_change() {
        gtk4::init().unwrap();
        let times = [
            "2026-12-13T23:00:00Z",
            "2026-12-14T00:00:00Z",
            "2026-12-14T01:00:00Z",
        ]
        .map(|s| s.parse().unwrap());
        let scale = Scale::with_range(Orientation::Horizontal, 0.0, 2.0, 1.0);
        scale.set_draw_value(false);
        scale.set_margin_start(16);
        scale.set_margin_end(16);
        for (index, label) in refs_timeline_labels(&times, &chrono::Utc)
            .0
            .iter()
            .enumerate()
        {
            scale.add_mark(index as f64, gtk4::PositionType::Bottom, Some(label));
        }
        let dates = DrawingArea::new();
        dates.set_content_height(18);
        dates.set_margin_start(16);
        dates.set_margin_end(16);
        let container = GBox::new(Orientation::Vertical, 0);
        container.append(&scale);
        container.append(&dates);
        container.allocate(300, 100, -1, None);
        let origin = scale
            .compute_point(&dates, &gtk4::graphene::Point::new(0.0, 0.0))
            .unwrap();
        let range = scale.range_rect();
        let (start, end) = scale.slider_range();
        let first = (start + end) as f32 / 2.0 + origin.x();
        let step = (range.width() - range.height()) as f32 / 2.0;
        let marks: Vec<_> = descendants(scale.upcast_ref())
            .into_iter()
            .filter(|widget| widget.css_name() == "mark")
            .collect();
        assert_eq!(marks.len(), times.len());
        for (index, mark) in marks.iter().enumerate() {
            let children = descendants(mark);
            let indicator = children
                .iter()
                .find(|widget| widget.css_name() == "indicator")
                .unwrap()
                .compute_bounds(&scale)
                .unwrap();
            let label = children
                .iter()
                .find(|widget| widget.is::<Label>())
                .unwrap()
                .compute_bounds(&scale)
                .unwrap();
            let center = |rect: &gtk4::graphene::Rect| rect.x() + rect.width() / 2.0;
            assert!((center(&indicator) - center(&label)).abs() <= 1.0);
            assert!((center(&indicator) + origin.x() - (first + index as f32 * step)).abs() <= 2.0);
        }
    }

    fn activate(tree: &TreeView, id: &str) {
        let model = tree.model().unwrap();
        let category = model.iter_first().unwrap();
        loop {
            if let Some(product) = model.iter_children(Some(&category)) {
                loop {
                    if model.get::<String>(&product, 1) == id {
                        tree.emit_by_name::<()>(
                            "row-activated",
                            &[&model.path(&product), &tree.column(0).unwrap()],
                        );
                        return;
                    }
                    if !model.iter_next(&product) {
                        break;
                    }
                }
            }
            assert!(model.iter_next(&category), "product {id} not found");
        }
    }

    fn wait_for(widgets: &[gtk4::Widget], expected: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            while glib::MainContext::default().iteration(false) {}
            let text = widgets
                .iter()
                .filter_map(|w| w.clone().downcast::<Label>().ok())
                .map(|l| l.text().to_string())
                .collect::<Vec<_>>()
                .join(" | ");
            if text.contains(expected) {
                return;
            }
            assert!(
                !text.contains("REFS unavailable:") && !text.contains("REFS frame unavailable:"),
                "{text}"
            );
            assert!(std::time::Instant::now() < deadline, "timed out: {text}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    #[ignore = "requires a GTK display and live SPC data"]
    fn refs_pane_loads_a_product_and_preserves_favorites() {
        gtk4::init().unwrap();
        let config = Rc::new(RefCell::new(Config::default()));
        let pane = build_models_pane(Rc::clone(&config));
        descendants(pane.upcast_ref())
            .iter()
            .find_map(|w| w.clone().downcast::<gtk4::Expander>().ok())
            .unwrap()
            .set_expanded(true);
        let widgets = descendants(pane.upcast_ref());
        let tree = widgets
            .iter()
            .find_map(|w| w.clone().downcast::<TreeView>().ok())
            .unwrap();
        activate(&tree, "stp");
        wait_for(&widgets, "refs-spc | Init");
        let timeline = widgets
            .iter()
            .find_map(|w| w.clone().downcast::<Scale>().ok())
            .unwrap();
        let marks: Vec<String> = descendants(timeline.upcast_ref())
            .iter()
            .filter_map(|w| w.clone().downcast::<Label>().ok())
            .map(|label| label.text().to_string())
            .collect();
        assert_eq!(marks.len(), timeline.adjustment().upper() as usize + 1);
        assert!(marks.iter().all(|mark| !mark.contains('\n')));
        assert!(marks.iter().all(|mark| !mark.contains('/')));
        timeline.set_value(1.0);
        wait_for(&widgets, "F+002");
        let roads = widgets
            .iter()
            .find_map(|w| {
                let button = w.clone().downcast::<gtk4::CheckButton>().ok()?;
                (button.label().as_deref() == Some("Major highways")).then_some(button)
            })
            .unwrap();
        roads.set_active(true);
        wait_for(&widgets, "F+002");
        let status_label = widgets
            .iter()
            .find_map(|w| {
                let label = w.clone().downcast::<Label>().ok()?;
                label.text().contains("refs-spc | Init").then_some(label)
            })
            .unwrap();
        timeline.set_value(0.0);
        assert!(status_label.text().starts_with("Loading REFS frame"));
        wait_for(&widgets, "F+001");
        timeline.set_value(1.0);
        assert!(status_label.text().contains("F+002"));
        let animate = widgets
            .iter()
            .find_map(|w| {
                let button = w.clone().downcast::<Button>().ok()?;
                (button.label().as_deref() == Some("▶ Animate")).then_some(button)
            })
            .unwrap();
        animate.emit_clicked();
        wait_for(&widgets, "F+003");
        animate.emit_clicked();
        let favorite = widgets
            .iter()
            .find_map(|w| {
                let button = w.clone().downcast::<ToggleButton>().ok()?;
                (button.tooltip_text().as_deref() == Some("Toggle favorite")).then_some(button)
            })
            .unwrap();
        favorite.set_active(true);
        assert_eq!(config.borrow().model_favorites, ["stp"]);
        activate(&tree, "member_cref");
        wait_for(&widgets, "refs-spc | Init");
        let member = widgets
            .iter()
            .find_map(|w| {
                let combo = w.clone().downcast::<DropDown>().ok()?;
                (combo.tooltip_text().as_deref() == Some("REFS ensemble member")).then_some(combo)
            })
            .unwrap();
        assert!(member.model().unwrap().n_items() > 1);
        member.set_selected(1);
        wait_for(&widgets, "refs-spc | Init");
        let model_combo = widgets
            .iter()
            .find_map(|w| {
                let combo = w.clone().downcast::<DropDown>().ok()?;
                (combo.tooltip_text().as_deref() == Some("Model type")).then_some(combo)
            })
            .unwrap();
        activate(&tree, "snow1");
        model_combo.set_selected(1);
        assert_eq!(config.borrow().ncep_model_type, "gfs");
        let sector = widgets
            .iter()
            .find_map(|w| {
                let combo = w.clone().downcast::<DropDown>().ok()?;
                (combo.tooltip_text().as_deref() == Some("Area / Sector")).then_some(combo)
            })
            .unwrap();
        sector.set_selected(1);
        let selected_sector = config.borrow().ncep_sector.clone();
        assert_ne!(selected_sector, "CONUS");
        model_combo.set_selected(0);
        assert_eq!(config.borrow().ncep_model_type, "refs");
        assert_eq!(config.borrow().ncep_sector, selected_sector);
        model_combo.set_selected(1);
        assert_eq!(config.borrow().ncep_sector, selected_sector);
        model_combo.set_selected(0);
        assert_eq!(config.borrow().model_favorites, ["stp"]);
        std::thread::sleep(std::time::Duration::from_secs(2));
        while glib::MainContext::default().iteration(false) {}
        assert!(widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<Label>().ok())
            .any(|l| l.text().contains("Select a product")));
    }
}
