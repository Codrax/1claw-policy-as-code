use crate::access;
use crate::app::{App, Tab};
use crate::config;
use crate::lint::Level;
use crate::model::FILE_NAME;
use crate::plan::{Action, Change, Group, Outcome};
use crate::theme::{self, Role, Scheme, chip, dialog, field_label, segmented};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use egui::text::{CCursor, CCursorRange, LayoutJob};
use std::collections::HashMap;

fn pane(sc: &Scheme) -> egui::Frame {
    egui::Frame::new().fill(sc.surface_container_low).inner_margin(Margin { left: 0, right: 12, top: 0, bottom: 12 })
}

fn sheet(ui: &mut egui::Ui, sc: &Scheme, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(sc.surface).corner_radius(CornerRadius::same(24)).inner_margin(Margin::same(20)).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        add(ui)
    });
}

fn right_row(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 44.0), egui::Layout::right_to_left(egui::Align::Center), add);
}

/// green / amber / red, readable on both themes (the seed doesn't decide these)
pub fn action_color(sc: &Scheme, a: Action) -> Color32 {
    match a {
        Action::Create => sc.success,
        Action::Update => amber(sc),
        Action::Delete => sc.error,
    }
}

fn amber(sc: &Scheme) -> Color32 {
    if sc.dark { Color32::from_rgb(0xF2, 0xB8, 0x4B) } else { Color32::from_rgb(0x9A, 0x62, 0x00) }
}

fn tint_chip(ui: &mut egui::Ui, sc: &Scheme, text: &str, c: Color32) {
    egui::Frame::new().fill(theme::mix(sc.surface, c, 0.2)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(9, 2)).show(ui, |ui| {
        ui.label(RichText::new(text).small().strong().color(c));
    });
}

fn count_chip(ui: &mut egui::Ui, sc: &Scheme, a: Action, n: usize) {
    tint_chip(ui, sc, &format!("{} {n}", a.sign()), action_color(sc, a));
}

fn badge(ui: &mut egui::Ui, sc: &Scheme, a: Action) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
    let c = action_color(sc, a);
    ui.painter().circle_filled(r.center(), 11.0, theme::mix(sc.surface, c, 0.22));
    let sign = match a {
        Action::Create => "+",
        Action::Update => "~",
        Action::Delete => "−",
    };
    ui.painter().text(r.center() + egui::vec2(0.0, -0.5), egui::Align2::CENTER_CENTER, sign, egui::FontId::monospace(15.0), c);
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    let sc = theme::scheme(ctx);
    egui::SidePanel::left("editor")
        .resizable(true)
        .show_separator_line(false)
        .default_width(520.0)
        .width_range(380.0..=900.0)
        .frame(egui::Frame::new().fill(sc.surface_container_low).inner_margin(Margin { left: 12, right: 6, top: 0, bottom: 12 }))
        .show(ctx, |ui| sheet(ui, &sc, |ui| editor(app, ui, &sc)));
    egui::CentralPanel::default().frame(pane(&sc)).show(ctx, |ui| {
        ui.add_space(0.0);
        egui::Frame::new().inner_margin(Margin { left: 6, ..Default::default() }).show(ui, |ui| sheet(ui, &sc, |ui| right(app, ui, &sc)));
    });
    confirm_apply(app, ctx, &sc);
    confirm_import(app, ctx, &sc);
    keys_dialog(app, ctx, &sc);
    browse_dialog(app, ctx, &sc);
}

// --- editor ---

fn highlight(text: &str, sc: &Scheme, marks: &HashMap<usize, Level>, wrap: f32) -> LayoutJob {
    let mono = egui::FontId::monospace(13.5);
    let fmt = |c: Color32| egui::TextFormat::simple(mono.clone(), c);
    let mut job = LayoutJob::default();
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let bg = match marks.get(&(n + 1)) {
            Some(Level::Error) => theme::mix(sc.surface, sc.error, 0.16),
            Some(Level::Warning) => theme::mix(sc.surface, amber(sc), 0.14),
            None => Color32::TRANSPARENT,
        };
        let mut push = |s: &str, c: Color32| {
            if !s.is_empty() {
                job.append(s, 0.0, egui::TextFormat { background: bg, ..fmt(c) });
            }
        };
        let body = line.trim_end_matches('\n');
        let trimmed = body.trim_start();
        let lead = &body[..body.len() - trimmed.len()];
        push(lead, sc.on_surface);
        if trimmed.starts_with('#') {
            push(trimmed, sc.on_surface_variant);
        } else {
            let mut rest = trimmed;
            if let Some(r) = rest.strip_prefix("- ") {
                push("- ", sc.outline);
                rest = r;
            }
            let (key, value) = match rest.find(':') {
                Some(i) if rest[..i].chars().all(|c| c.is_alphanumeric() || "_-. ".contains(c)) => (&rest[..=i], &rest[i + 1..]),
                _ => ("", rest),
            };
            let k = key.trim_end_matches(':');
            push(key, if lead.len() <= 2 && !body.starts_with(' ') || lead.len() == 2 { sc.primary } else { sc.on_surface_variant });
            let (val, comment) = match value.find(" #") {
                Some(i) => (&value[..i], &value[i..]),
                None => (value, ""),
            };
            let vc = match k {
                "allow" => sc.success,
                "deny" => sc.error,
                "path" => sc.tertiary,
                "agent" | "user" => sc.on_surface,
                "prune" if val.trim() == "true" => sc.error,
                _ => sc.on_surface,
            };
            push(val, vc);
            push(comment, sc.on_surface_variant);
        }
        if line.ends_with('\n') {
            push("\n", sc.on_surface);
        }
    }
    job.wrap.max_width = wrap;
    job
}

fn editor(app: &mut App, ui: &mut egui::Ui, sc: &Scheme) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("📄").size(18.0).color(sc.primary));
        ui.vertical(|ui| {
            ui.label(RichText::new(app.file.as_ref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| FILE_NAME.into())).size(18.0).color(sc.on_surface));
            let mut dir = app.file_label();
            if let Some(i) = dir.rfind('/') {
                dir.truncate(i);
            }
            ui.label(RichText::new(dir).small().monospace().color(sc.on_surface_variant));
        });
        right_row(ui, |ui| {
            if ui.add_enabled(app.dirty(), sc.filled("💾  Save")).on_hover_text("Ctrl+S").clicked() {
                app.save();
            }
            if ui.add(sc.tonal("🗁  Open")).on_hover_text("open a file or a repo folder").clicked() {
                app.browse_open();
            }
            if app.dirty() {
                ui.label(RichText::new("unsaved").color(amber(sc)));
            }
        });
    });
    ui.add_space(8.0);

    let marks: HashMap<usize, Level> = app.issues.iter().filter_map(|i| i.line.map(|l| (l, i.level))).fold(HashMap::new(), |mut m, (l, v)| {
        let e = m.entry(l).or_insert(v);
        if v < *e {
            *e = v;
        }
        m
    });
    let issues_h = if app.issues.is_empty() { 44.0 } else { (36.0 + app.issues.len().min(5) as f32 * 30.0).min(200.0) };
    let editor_h = (ui.available_height() - issues_h - 12.0).max(120.0);
    let id = egui::Id::new("yaml-editor");
    let row_h = ui.fonts(|f| f.row_height(&egui::FontId::monospace(13.5)));

    let mut scroll = egui::ScrollArea::vertical().id_salt("ed-scroll").max_height(editor_h).auto_shrink([false, false]);
    if let Some(line) = app.jump_to.take() {
        let idx: usize = app.text.split_inclusive('\n').take(line.saturating_sub(1)).map(|l| l.chars().count()).sum();
        if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id) {
            st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(idx))));
            st.store(ui.ctx(), id);
        }
        ui.ctx().memory_mut(|m| m.request_focus(id));
        scroll = scroll.vertical_scroll_offset(((line as f32 - 4.0) * row_h).max(0.0));
    }
    egui::Frame::new().fill(sc.surface_container_low).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(10)).show(ui, |ui| {
        scroll.show(ui, |ui| {
            let sc2 = sc.clone();
            let mut layouter = move |ui: &egui::Ui, text: &str, wrap: f32| ui.fonts(|f| f.layout_job(highlight(text, &sc2, &marks, wrap)));
            ui.add(
                egui::TextEdit::multiline(&mut app.text)
                    .id(id)
                    .code_editor()
                    .frame(false)
                    .desired_width(f32::INFINITY)
                    .desired_rows(((editor_h - 20.0) / row_h) as usize)
                    .lock_focus(true)
                    .layouter(&mut layouter),
            );
        });
    });
    ui.add_space(10.0);

    let errors = app.issues.iter().filter(|i| i.level == Level::Error).count();
    let warnings = app.issues.len() - errors;
    ui.horizontal(|ui| {
        field_label(ui, sc, "LINT");
        if app.issues.is_empty() {
            chip(ui, sc, "✔ looks good", Role::Success);
        }
        if errors > 0 {
            chip(ui, sc, &format!("✖ {errors} error{}", if errors == 1 { "" } else { "s" }), Role::Error);
        }
        if warnings > 0 {
            tint_chip(ui, sc, &format!("⚠ {warnings} warning{}", if warnings == 1 { "" } else { "s" }), amber(sc));
        }
    });
    if !app.issues.is_empty() {
        egui::ScrollArea::vertical().id_salt("lint").max_height(issues_h - 30.0).auto_shrink([false, true]).show(ui, |ui| {
            for i in app.issues.clone() {
                let (icon, c) = match i.level {
                    Level::Error => ("✖", sc.error),
                    Level::Warning => ("⚠", amber(sc)),
                };
                let text = format!("{icon}  {}{}: {}", i.line.map(|l| format!("line {l} · ")).unwrap_or_default(), i.at, i.msg);
                let r = ui.add(egui::Label::new(RichText::new(text).color(c)).truncate().sense(egui::Sense::click()));
                if r.clone().on_hover_text(&i.msg).clicked()
                    && let Some(l) = i.line
                {
                    app.jump_to = Some(l);
                }
            }
        });
    }
}

// --- right side: plan / access / log ---

fn right(app: &mut App, ui: &mut egui::Ui, sc: &Scheme) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Plan").size(22.0).color(sc.on_surface));
        right_row(ui, |ui| {
            let n = app.plan.as_ref().map(|p| p.changes.len()).unwrap_or(0);
            let ok = n > 0 && !app.applying && app.plan.as_ref().is_some_and(|p| p.errors.is_empty());
            let label = if app.applying { "Applying...".to_string() } else if n > 0 { format!("🚀  Apply {n}") } else { "🚀  Apply".into() };
            if ui.add_enabled(ok, sc.filled(&label).min_size(egui::vec2(0.0, 44.0))).clicked() {
                app.confirm_apply = true;
            }
            let connected = app.client.is_some();
            if ui.add_enabled(connected && !app.applying, sc.tonal("⟳  Refresh")).on_hover_text("read the org again").clicked() {
                app.refresh();
            }
            if ui.add_enabled(connected && !app.applying, sc.tonal("📥  Import")).on_hover_text("replace the editor with what's live").clicked() {
                if app.text.trim().is_empty() {
                    app.import();
                } else {
                    app.confirm_import = true;
                }
            }
        });
    });
    let sub = match (&app.live, app.fetched_at) {
        (Some(l), Some(t)) => format!("file vs 1Claw ({} vaults, {} agents, {} policies), read at {}", l.vaults.len(), l.agents.len(), l.policies.len(), t.format("%H:%M")),
        _ if app.client.is_none() => "not connected, lint and the access view work offline".into(),
        _ => "reading the org...".into(),
    };
    ui.label(RichText::new(sub).color(sc.on_surface_variant));
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        let log = if app.log.is_empty() { "Apply log".to_string() } else { format!("Apply log · {}", app.log.len()) };
        segmented(ui, sc, &mut app.tab, &[(Tab::Plan, "Plan"), (Tab::Access, "Who can access what"), (Tab::Log, &log)]);
        if let Some(p) = &app.plan {
            ui.add_space(8.0);
            for (a, label) in [(Action::Create, "to add"), (Action::Update, "to change"), (Action::Delete, "to remove")] {
                let n = p.count(a);
                let c = if n > 0 { action_color(sc, a) } else { sc.on_surface_variant };
                ui.label(RichText::new(format!("{} {n} {label}", a.sign())).color(c).strong());
                ui.add_space(4.0);
            }
        }
    });
    ui.add_space(10.0);
    match app.tab {
        Tab::Plan => plan_view(app, ui, sc),
        Tab::Access => access_view(app, ui, sc),
        Tab::Log => log_view(app, ui, sc),
    }
}

fn empty(ui: &mut egui::Ui, sc: &Scheme, icon: &str, title: &str, sub: &str, color: Color32) {
    ui.add_space(60.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(40.0).color(color));
        ui.add_space(6.0);
        ui.label(RichText::new(title).size(19.0).color(sc.on_surface));
        ui.label(RichText::new(sub).color(sc.on_surface_variant));
    });
}

fn plan_view(app: &mut App, ui: &mut egui::Ui, sc: &Scheme) {
    if crate::lint::has_errors(&app.issues) {
        return empty(ui, sc, "✖", "The file has errors", "fix the lint errors on the left, the plan updates as you type", sc.error);
    }
    if app.client.is_none() {
        empty(ui, sc, "🔑", "Connect 1Claw to see the plan", "the plan compares the file with your live org", sc.primary);
        ui.vertical_centered(|ui| {
            ui.add_space(10.0);
            if ui.add(sc.filled("🔑  Connect 1Claw")).clicked() {
                app.account.open = true;
            }
        });
        return;
    }
    let Some(p) = app.plan.clone() else {
        return empty(ui, sc, "⟳", "Reading the org...", "vaults, agents and every vault's policies", sc.primary);
    };
    egui::ScrollArea::vertical().id_salt("plan").auto_shrink([false, false]).show(ui, |ui| {
        for e in &p.errors {
            egui::Frame::new().fill(sc.error_container).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(format!("⚠ {e}")).color(sc.on_error_container));
            });
            ui.add_space(8.0);
        }
        if p.is_empty() {
            empty(ui, sc, "✔", "1Claw matches the file", "nothing to apply", sc.success);
            ui.add_space(30.0);
        }
        for (g, changes) in p.groups() {
            group_card(ui, sc, &g, &changes);
            ui.add_space(10.0);
        }
        if !p.unmanaged.is_empty() {
            egui::Frame::new().stroke(Stroke::new(1.0f32, sc.outline_variant)).corner_radius(CornerRadius::same(16)).inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Left alone").strong().color(sc.on_surface_variant));
                    ui.label(RichText::new("· in 1Claw, not in the file · `prune: true` would remove agents and policies").small().color(sc.on_surface_variant));
                });
                ui.add_space(4.0);
                for (_, u) in &p.unmanaged {
                    ui.label(RichText::new(format!("?  {u}")).color(sc.on_surface_variant));
                }
            });
        }
    });
}

fn group_card(ui: &mut egui::Ui, sc: &Scheme, g: &Group, changes: &[&Change]) {
    let (icon, name, kind) = match g {
        Group::Vault(v) => ("🔐", v.as_str(), "vault"),
        Group::Agent(a) => ("👤", a.as_str(), "agent"),
    };
    // a vault or agent that is itself created / deleted colors the whole card
    let whole = changes.iter().find(|c| matches!(c.op, crate::plan::Op::CreateVault { .. } | crate::plan::Op::CreateAgent { .. } | crate::plan::Op::DeleteAgent { .. })).map(|c| c.action);
    let fill = match whole {
        Some(a) => theme::mix(sc.surface_container_low, action_color(sc, a), 0.07),
        None => sc.surface_container_low,
    };
    egui::Frame::new().fill(fill).corner_radius(CornerRadius::same(16)).inner_margin(Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon).size(16.0));
            ui.label(RichText::new(name).size(17.0).strong().color(sc.on_surface));
            ui.label(RichText::new(kind).small().color(sc.on_surface_variant));
            ui.add_space(6.0);
            for a in [Action::Create, Action::Update, Action::Delete] {
                let n = changes.iter().filter(|c| c.action == a).count();
                if n > 0 {
                    count_chip(ui, sc, a, n);
                }
            }
        });
        ui.add_space(4.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        for c in changes {
            let (rect, _) = (ui.available_rect_before_wrap(), ());
            let top = rect.top();
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                badge(ui, sc, c.action);
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(&c.title).color(sc.on_surface)).truncate());
                if c.drift {
                    tint_chip(ui, sc, "drift", amber(sc));
                }
            });
            for d in &c.details {
                egui::Frame::new().inner_margin(Margin { left: 44, ..Default::default() }).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(d).monospace().size(11.5).color(sc.on_surface_variant)).truncate());
                });
            }
            let bottom = ui.min_rect().bottom();
            ui.painter().line_segment([egui::pos2(rect.left() - 6.0, top + 2.0), egui::pos2(rect.left() - 6.0, bottom - 2.0)], Stroke::new(3.0f32, action_color(sc, c.action)));
            ui.add_space(4.0);
        }
    });
}

fn access_view(app: &mut App, ui: &mut egui::Ui, sc: &Scheme) {
    let Some(cfg) = &app.cfg else {
        return empty(ui, sc, "✖", "Can't read the file", "fix the YAML errors first", sc.error);
    };
    let m = access::matrix(cfg, chrono::Utc::now());
    if m.agents.is_empty() || m.columns.is_empty() {
        return empty(ui, sc, "👤", "No agents or policies yet", "add some to the file to see who can reach what", sc.primary);
    }
    ui.label(RichText::new("From the file, not from 1Claw: what each agent could do on a path matching each pattern. Highest priority wins, deny beats allow at the same priority.").small().color(sc.on_surface_variant));
    ui.add_space(8.0);
    let col_w = 104.0;
    let name_w = 160.0;
    egui::ScrollArea::both().id_salt("matrix").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(name_w, 40.0), egui::Layout::left_to_right(egui::Align::BOTTOM), |ui| {
                ui.set_width(name_w);
                field_label(ui, sc, "AGENT  ·  PATH");
            });
            for (v, p) in &m.columns {
                ui.allocate_ui_with_layout(egui::vec2(col_w, 40.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(col_w);
                    ui.label(RichText::new(v).small().color(sc.on_surface_variant));
                    ui.add(egui::Label::new(RichText::new(p).monospace().color(sc.on_surface)).truncate()).on_hover_text(format!("{v}: {p}"));
                });
            }
        });
        ui.separator();
        for (r, a) in m.agents.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(egui::vec2(name_w, 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_width(name_w);
                    let c = if m.inactive[r] { sc.on_surface_variant } else { sc.on_surface };
                    ui.add(egui::Label::new(RichText::new(a).strong().color(c)).truncate());
                    if m.inactive[r] {
                        chip(ui, sc, "off", Role::Neutral);
                    }
                });
                for cell in &m.cells[r] {
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(col_w, 28.0), egui::Sense::hover());
                    let p = ui.painter();
                    match cell {
                        None => {
                            p.text(rect.left_center() + egui::vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, "no access", egui::FontId::proportional(11.5), sc.outline);
                            resp.on_hover_text("the agent is limited to other vaults");
                        }
                        Some(v) => {
                            let mut tip = String::new();
                            for (i, (verdict, l)) in v.iter().zip(["R", "W", "D", "L"]).enumerate() {
                                let x = rect.left() + i as f32 * 24.0;
                                let pill = egui::Rect::from_min_size(egui::pos2(x, rect.top() + 3.0), egui::vec2(21.0, 22.0));
                                let denied = verdict.why.starts_with("denied");
                                let (bg, fg) = if verdict.allowed {
                                    (sc.success_container, sc.on_success_container)
                                } else if denied {
                                    (theme::mix(sc.surface, sc.error, 0.18), sc.error)
                                } else {
                                    (Color32::TRANSPARENT, sc.outline_variant)
                                };
                                let bg = if m.inactive[r] && verdict.allowed { theme::mix(bg, sc.surface, 0.6) } else { bg };
                                p.rect_filled(pill, CornerRadius::same(7), bg);
                                if !verdict.allowed && !denied {
                                    p.rect_stroke(pill, CornerRadius::same(7), Stroke::new(1.0f32, sc.outline_variant), egui::StrokeKind::Inside);
                                }
                                p.text(pill.center(), egui::Align2::CENTER_CENTER, l, egui::FontId::monospace(12.5), fg);
                                tip.push_str(&format!("{}: {}\n", ["read", "write", "delete", "list"][i], verdict.why));
                            }
                            resp.on_hover_text(tip.trim_end());
                        }
                    }
                }
            });
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            for (bg, fg, t) in [
                (sc.success_container, sc.on_success_container, "allowed"),
                (theme::mix(sc.surface, sc.error, 0.18), sc.error, "denied by a deny policy"),
                (Color32::TRANSPARENT, sc.outline, "no policy"),
            ] {
                let (r, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(5), bg);
                ui.painter().rect_stroke(r, CornerRadius::same(5), Stroke::new(1.0f32, theme::mix(fg, bg, 0.5)), egui::StrokeKind::Inside);
                ui.label(RichText::new(t).small().color(sc.on_surface_variant));
                ui.add_space(10.0);
            }
            ui.label(RichText::new("R read · W write · D delete · L list").small().color(sc.on_surface_variant));
        });
    });
}

fn log_view(app: &mut App, ui: &mut egui::Ui, sc: &Scheme) {
    if app.log.is_empty() && !app.applying {
        return empty(ui, sc, "📜", "Nothing applied yet", "apply results show up here, step by step", sc.primary);
    }
    egui::ScrollArea::vertical().id_salt("log").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        for s in &app.log {
            ui.horizontal(|ui| {
                let (icon, c, note) = match &s.outcome {
                    Outcome::Done => ("✔", sc.success, String::new()),
                    Outcome::Queued(id) => ("🕑", amber(sc), format!("queued for approval {id}")),
                    Outcome::Failed(e) => ("✖", sc.error, e.clone()),
                };
                ui.label(RichText::new(icon).color(c));
                badge(ui, sc, s.action);
                ui.add(egui::Label::new(RichText::new(&s.title).color(sc.on_surface)).truncate());
                if !note.is_empty() {
                    ui.label(RichText::new(note).small().color(c));
                }
            });
        }
        if app.applying {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().color(sc.primary));
                ui.label(RichText::new("applying...").color(sc.on_surface_variant));
            });
        }
        if let Some(s) = &app.log_summary {
            ui.add_space(10.0);
            ui.label(RichText::new(s).strong().color(sc.on_surface));
            if app.log.iter().any(|s| matches!(s.outcome, Outcome::Queued(_))) {
                ui.label(RichText::new("Queued changes stay in the plan until someone approves them in 1Claw.").small().color(sc.on_surface_variant));
            }
        }
    });
}

// --- dialogs ---

fn confirm_apply(app: &mut App, ctx: &egui::Context, sc: &Scheme) {
    if !app.confirm_apply {
        return;
    }
    let Some(p) = app.plan.clone() else {
        app.confirm_apply = false;
        return;
    };
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut go = false;
    let host = app.base_url().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string();
    dialog(ctx, "Apply to 1Claw?", |ui| {
        ui.set_width(520.0);
        ui.label(RichText::new(format!("{} changes on {host}, in this order: vaults, agents, policies (denies first), removals last.", p.changes.len())).color(sc.on_surface_variant));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            tint_chip(ui, sc, &format!("+ {} to add", p.count(Action::Create)), action_color(sc, Action::Create));
            tint_chip(ui, sc, &format!("~ {} to change", p.count(Action::Update)), action_color(sc, Action::Update));
            tint_chip(ui, sc, &format!("− {} to remove", p.count(Action::Delete)), action_color(sc, Action::Delete));
        });
        let dels: Vec<&Change> = p.changes.iter().filter(|c| c.action == Action::Delete || c.title.starts_with("disable")).collect();
        if !dels.is_empty() {
            ui.add_space(10.0);
            field_label(ui, sc, "THESE TAKE ACCESS AWAY");
            for c in dels {
                ui.add(egui::Label::new(RichText::new(format!("−  {}", c.title)).color(sc.error)).truncate());
            }
        }
        if p.changes.iter().any(|c| matches!(c.op, crate::plan::Op::CreateAgent { .. })) {
            ui.add_space(10.0);
            ui.label(RichText::new("🔑 New agents get an API key that's shown once, right after apply. It isn't stored anywhere.").color(sc.on_surface_variant));
        }
        ui.add_space(14.0);
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(sc.filled(&format!("🚀  Apply {} changes", p.changes.len()))).clicked() {
                go = true;
            }
            if ui.add(sc.text_button("Cancel", sc.primary)).clicked() {
                close = true;
            }
        });
    });
    if go {
        app.apply();
    } else if close {
        app.confirm_apply = false;
    }
}

fn confirm_import(app: &mut App, ctx: &egui::Context, sc: &Scheme) {
    if !app.confirm_import {
        return;
    }
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut go = false;
    dialog(ctx, "Import from 1Claw?", |ui| {
        ui.set_width(440.0);
        ui.label(RichText::new("Replaces the editor with the org as it is now: every vault, agent and policy. Nothing is saved until you press Save.").color(sc.on_surface_variant));
        if app.dirty() {
            ui.add_space(6.0);
            ui.label(RichText::new("⚠ You have unsaved edits, they'd be lost.").color(amber(sc)));
        }
        ui.add_space(14.0);
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(sc.filled("📥  Import")).clicked() {
                go = true;
            }
            if ui.add(sc.text_button("Cancel", sc.primary)).clicked() {
                close = true;
            }
        });
    });
    if go {
        app.import();
    } else if close {
        app.confirm_import = false;
    }
}

fn keys_dialog(app: &mut App, ctx: &egui::Context, sc: &Scheme) {
    if app.keys.is_empty() {
        return;
    }
    let mut done = false;
    let mut save = false;
    dialog(ctx, "🔑 New agent keys", |ui| {
        ui.set_width(560.0);
        ui.label(RichText::new("Shown once. claw-plan doesn't store them, so copy them now or save them to a private file.").color(sc.on_surface_variant));
        ui.add_space(10.0);
        for (name, key) in &app.keys {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(egui::vec2(130.0, 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_width(130.0);
                    ui.add(egui::Label::new(RichText::new(name).strong().color(sc.on_surface)).truncate());
                });
                let mut k = key.as_str();
                ui.add(egui::TextEdit::singleline(&mut k).font(egui::TextStyle::Monospace).desired_width(300.0));
                if ui.add(sc.tonal("📋 Copy")).clicked() {
                    ui.ctx().copy_text(key.clone());
                }
            });
        }
        ui.add_space(10.0);
        field_label(ui, sc, "SAVE TO A FILE (0600)");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut app.keys_path).margin(Margin::symmetric(12, 8)).desired_width(400.0));
            if ui.add_enabled(!app.keys_path.trim().is_empty(), sc.tonal("💾 Save")).clicked() {
                save = true;
            }
        });
        ui.add_space(14.0);
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(sc.filled("Done, forget them")).clicked() {
                done = true;
            }
        });
    });
    if save {
        let p = config::expand(&app.keys_path);
        match crate::cli::write_private(&p, &crate::cli::keys_file(&app.keys)) {
            Ok(_) => app.info(format!("Saved to {} (0600)", config::pretty(&p))),
            Err(e) => app.error(format!("couldn't save: {e}")),
        }
    }
    if done {
        app.keys.clear();
        ctx.copy_text(String::new());
    }
}

fn browse_dialog(app: &mut App, ctx: &egui::Context, sc: &Scheme) {
    if !app.browse.open {
        return;
    }
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut open: Option<std::path::PathBuf> = None;
    let mut cd: Option<std::path::PathBuf> = None;
    dialog(ctx, "Open a file or repo", |ui| {
        ui.set_width(560.0);
        ui.label(RichText::new("Pick a YAML file, or a folder with a 1claw.yaml in it. A path that doesn't exist yet starts a new file.").color(sc.on_surface_variant));
        ui.add_space(8.0);
        let r = ui.add(egui::TextEdit::singleline(&mut app.browse.input).font(egui::TextStyle::Monospace).margin(Margin::symmetric(12, 8)).desired_width(f32::INFINITY));
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            open = Some(config::expand(&app.browse.input));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add(sc.text_button("⬆ Up", sc.primary)).clicked()
                && let Some(p) = app.browse.dir.parent()
            {
                cd = Some(p.to_path_buf());
            }
            ui.label(RichText::new(config::pretty(&app.browse.dir)).monospace().small().color(sc.on_surface_variant));
        });
        egui::Frame::new().fill(sc.surface_container).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(6)).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, false]).show(ui, |ui| {
                let mut entries: Vec<(bool, String, std::path::PathBuf)> = std::fs::read_dir(&app.browse.dir)
                    .map(|rd| {
                        rd.filter_map(|e| e.ok())
                            .map(|e| (e.path().is_dir(), e.file_name().to_string_lossy().to_string(), e.path()))
                            .filter(|(d, n, _)| !n.starts_with('.') && (*d || n.ends_with(".yaml") || n.ends_with(".yml")))
                            .collect()
                    })
                    .unwrap_or_default();
                entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
                for (is_dir, name, path) in entries {
                    let has = is_dir && (path.join(FILE_NAME).exists() || path.join("1claw.yml").exists());
                    let label = if is_dir { format!("🗀  {name}{}", if has { "   ·  1claw.yaml" } else { "" }) } else { format!("📄  {name}") };
                    let r = theme::nav_item(ui, sc, &label, false, 34.0);
                    if r.clicked() {
                        if is_dir && !has {
                            cd = Some(path);
                        } else {
                            open = Some(path);
                        }
                    } else if r.double_clicked() && is_dir {
                        cd = Some(path);
                    }
                }
            });
        });
        if !app.settings.recent.is_empty() {
            ui.add_space(8.0);
            field_label(ui, sc, "RECENT");
            for r in app.settings.recent.clone().iter().take(4) {
                let p = std::path::PathBuf::from(r);
                if ui.add(sc.text_button(&config::pretty(&p), sc.primary)).clicked() {
                    open = Some(p);
                }
            }
        }
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(sc.filled("Open")).clicked() {
                open = Some(config::expand(&app.browse.input));
            }
            if ui.add(sc.text_button("Cancel", sc.primary)).clicked() {
                close = true;
            }
        });
    });
    if let Some(d) = cd {
        app.browse.input = config::pretty(&d.join(FILE_NAME));
        app.browse.dir = d;
    }
    if let Some(p) = open {
        if p.is_dir() && !p.join(FILE_NAME).exists() && !p.join("1claw.yml").exists() {
            app.browse.input = config::pretty(&p.join(FILE_NAME));
            app.browse.dir = p;
        } else {
            app.browse.open = false;
            app.open(p);
        }
    } else if close {
        app.browse.open = false;
    }
}
