// Included in app.rs: title-bar version readout, one-click upgrade and result dialogs.

/// The small state machine behind the title-bar upgrade control. Only
/// `Available` and transient failures are clickable; the rest are read-only
/// progress readouts so a second click cannot start a parallel download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdatePhase {
    Checking,
    Idle,
    Available,
    Downloading { received: u64, total: u64 },
    Installing,
    Restarting,
}

#[derive(Clone, Debug)]
struct UpdateFailure {
    stage: UpdateStage,
    version: Option<String>,
    detail: String,
}

impl ConverterApp {
    /// Network activity that must not be interrupted by a new conversion.
    fn is_updating(&self) -> bool {
        matches!(self.update_phase, UpdatePhase::Downloading { .. } | UpdatePhase::Installing | UpdatePhase::Restarting)
    }

    /// States whose worker channel still needs to be polled.
    fn update_needs_poll(&self) -> bool {
        matches!(self.update_phase, UpdatePhase::Checking) || self.is_updating()
    }

    fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        self.update_phase = UpdatePhase::Checking;
        self.update_check_error = None;
        self.update_rx = Some(update::spawn_check(update::manifest_url()));
    }

    fn version_tooltip(&self) -> String {
        let mut tip = tf(self.lang, "version_current", &[("version", update::CURRENT_VERSION)]);
        match &self.update_phase {
            UpdatePhase::Checking => {
                tip.push('\n');
                tip.push_str(self.t("version_tip_checking"));
            }
            UpdatePhase::Idle => {
                tip.push('\n');
                if self.update_check_error.is_some() {
                    tip.push_str(self.t("version_tip_unavailable"));
                } else {
                    tip.push_str(self.t("version_tip_uptodate"));
                }
            }
            UpdatePhase::Available => {
                if let Some(m) = &self.update_manifest {
                    tip.push('\n');
                    tip.push_str(&tf(self.lang, "update_tip_available", &[("version", &format!("v{}", m.version))]));
                }
            }
            UpdatePhase::Downloading { .. } | UpdatePhase::Installing | UpdatePhase::Restarting => {
                tip.push('\n');
                tip.push_str(self.t("update_tip_running"));
            }
        }
        tip
    }

    /// Version chip + conditional upgrade pill, drawn just after the wordmark.
    fn draw_header_update(&mut self, ui: &mut Ui, painter: &egui::Painter, title_right: f32, row_cy: f32, actions: &mut Vec<Action>) {
        let p = self.pal.clone();
        let lang = self.lang;

        // Current version: always visible, quiet, monospaced like a reel stamp.
        let version_label = format!("v{}", update::CURRENT_VERSION);
        let version_font = theme::font(theme::scale::CAPTION);
        let vw = painter.layout_no_wrap(version_label.clone(), version_font.clone(), p.muted).size().x;
        let chip = Rect::from_min_size(pos2(title_right + 13.0, row_cy - 11.0), vec2(vw + 18.0, 22.0));
        painter.rect_filled(chip, CornerRadius::same(6), p.raised);
        painter.rect_stroke(chip, CornerRadius::same(6), Stroke::new(1.0, p.line), StrokeKind::Inside);
        painter.text(pos2(chip.center().x, chip.center().y - 0.5), Align2::CENTER_CENTER, version_label, version_font, p.muted);
        let vr = ui.interact(chip, Id::new("version_chip"), Sense::hover());
        a11y::text(&vr, format!("v{}", update::CURRENT_VERSION));
        let _ = vr.on_hover_text(self.version_tooltip());

        // Upgrade pill follows only while a newer release exists or is installing.
        let (label, enabled, tip, progress) = match &self.update_phase {
            UpdatePhase::Available => {
                let Some(m) = &self.update_manifest else { return };
                let v = format!("v{}", m.version);
                (
                    tf(lang, "update_badge_available", &[("version", &v)]),
                    true,
                    tf(lang, "update_tip_available", &[("version", &v)]),
                    None,
                )
            }
            UpdatePhase::Downloading { received, total } => {
                let pct = if *total == 0 {
                    0
                } else {
                    ((*received as f64 / *total as f64) * 100.0).floor().clamp(0.0, 100.0) as u32
                };
                let frac = if *total == 0 { 0.0 } else { (*received as f64 / *total as f64).clamp(0.0, 1.0) as f32 };
                (
                    tf(lang, "update_badge_downloading", &[("pct", &pct.to_string())]),
                    false,
                    tr(lang, "update_tip_running").to_string(),
                    Some(frac),
                )
            }
            UpdatePhase::Installing => (tr(lang, "update_badge_installing").to_string(), false, tr(lang, "update_tip_running").to_string(), None),
            UpdatePhase::Restarting => (tr(lang, "update_badge_restarting").to_string(), false, tr(lang, "update_tip_running").to_string(), None),
            UpdatePhase::Checking | UpdatePhase::Idle => return,
        };

        let font = theme::font(theme::scale::CAPTION);
        let icon_sz = 14.0;
        let gap = 6.0;
        let pad_x = 10.0;
        let h = 26.0;
        let tw = painter.layout_no_wrap(label.clone(), font.clone(), p.accent_text).size().x;
        let w = pad_x * 2.0 + icon_sz + gap + tw;
        let rect = Rect::from_min_size(pos2(chip.right() + 8.0, row_cy - h / 2.0), vec2(w, h));
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let mut resp = ui.interact(rect, Id::new("update_badge"), sense);
        a11y::button(&resp, enabled && ui.is_enabled(), &label);
        if enabled {
            resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        }
        let key_click = enabled && resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
        let hovered = enabled && resp.hovered();
        let pressed = enabled && resp.is_pointer_button_down_on();
        let fill = if enabled && hovered && !pressed { p.accent_tint_hi } else { p.accent_tint };
        let stroke = if hovered || pressed { p.accent } else { p.accent_border };
        painter.rect_filled(rect, CornerRadius::same(13), fill);
        // Download progress is a hairline along the bottom edge of the pill;
        // the percentage itself is always written out, never colour-only.
        if let Some(frac) = progress {
            if frac > 0.0 {
                let inset = 9.0;
                let avail = (rect.width() - inset * 2.0).max(1.0);
                let bar = Rect::from_min_size(pos2(rect.left() + inset, rect.bottom() - 3.5), vec2((avail * frac).max(2.0), 1.8));
                painter.rect_filled(bar, CornerRadius::same(1), p.accent);
            }
        }
        painter.rect_stroke(rect, CornerRadius::same(13), Stroke::new(1.0, stroke), StrokeKind::Inside);
        if enabled && resp.has_focus() {
            painter.rect_stroke(rect.expand(2.0), CornerRadius::same(15), Stroke::new(1.5, p.accent), StrokeKind::Inside);
        }
        let start_x = rect.left() + pad_x;
        let ir = Rect::from_center_size(pos2(start_x + icon_sz / 2.0, rect.center().y), Vec2::splat(icon_sz));
        icons::update(painter, ir, p.accent_text, 1.65);
        painter.text(pos2(start_x + icon_sz + gap, rect.center().y - 0.5), Align2::LEFT_CENTER, label, font, p.accent_text);
        let resp = resp.on_hover_text(tip);
        if enabled && (resp.clicked() || key_click) {
            actions.push(Action::StartUpdate);
        }
    }

    /// User gesture from the upgrade pill. Never interrupts an active batch.
    fn begin_update(&mut self, ctx: &egui::Context) {
        if self.is_busy() {
            self.set_notice(NoticeKind::Info, self.t("update_wait_title").into(), self.t("update_wait_msg").into());
            return;
        }
        if self.update_phase != UpdatePhase::Available || self.update_rx.is_some() {
            return;
        }
        let Some(manifest) = self.update_manifest.clone() else { return };
        self.update_failure = None;
        self.update_phase = UpdatePhase::Downloading { received: 0, total: manifest.asset.size };
        self.update_rx = Some(update::spawn_install(manifest, update::CURRENT_VERSION.to_string()));
        ctx.request_repaint();
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.update_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if events.is_empty() && !disconnected {
            return;
        }
        for ev in events {
            match ev {
                UpdaterEvent::Checked(res) => {
                    match res {
                        Ok(Some(manifest)) => {
                            self.update_manifest = Some(manifest);
                            self.update_check_error = None;
                            self.update_phase = UpdatePhase::Available;
                        }
                        Ok(None) => {
                            self.update_manifest = None;
                            self.update_check_error = None;
                            self.update_phase = UpdatePhase::Idle;
                        }
                        Err(e) => {
                            // Offline is a normal condition for a converter: stay quiet
                            // in the workspace, but remember why on the version tooltip.
                            self.update_manifest = None;
                            self.update_check_error = Some(e.to_string());
                            self.update_phase = UpdatePhase::Idle;
                        }
                    }
                    self.update_rx = None;
                }
                UpdaterEvent::Progress { received, total } => {
                    if matches!(self.update_phase, UpdatePhase::Downloading { .. }) {
                        self.update_phase = UpdatePhase::Downloading { received, total };
                    }
                }
                UpdaterEvent::Installing { .. } => {
                    if self.is_updating() {
                        self.update_phase = UpdatePhase::Installing;
                    }
                }
                UpdaterEvent::Installed { .. } => {
                    self.update_phase = UpdatePhase::Restarting;
                    self.update_rx = None;
                    ctx.request_repaint();
                    // The verified installer is running and waits for this PID.
                    // Close through the normal viewport path so it can replace
                    // files; Setup relaunches the new version with the report.
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                UpdaterEvent::Failed { stage, version, error } => {
                    self.update_rx = None;
                    self.update_failure = Some(UpdateFailure { stage, version: version.map(|v| v.to_string()), detail: error.to_string() });
                    self.update_phase = if self.update_manifest.is_some() { UpdatePhase::Available } else { UpdatePhase::Idle };
                }
            }
        }
        // A worker can vanish without sending a terminal event (for example a
        // panic while resolving a network path). If no queued event settled
        // the phase, never leave it latched to Checking/Downloading forever.
        if disconnected && self.update_rx.is_some() {
            self.update_rx = None;
            if matches!(self.update_phase, UpdatePhase::Checking) {
                self.update_check_error = Some("update check stopped unexpectedly".to_string());
                self.update_phase = UpdatePhase::Idle;
            } else if self.is_updating() {
                self.update_failure = Some(UpdateFailure {
                    stage: UpdateStage::Download,
                    version: None,
                    detail: "update worker stopped unexpectedly".to_string(),
                });
                self.update_phase = if self.update_manifest.is_some() { UpdatePhase::Available } else { UpdatePhase::Idle };
            }
        }
        ctx.request_repaint();
    }

    fn draw_update_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(report) = self.update_report.clone() {
            if self.draw_update_success(ctx, &report) {
                self.update_report = None;
            }
        }
        if let Some(failure) = self.update_failure.clone() {
            match self.draw_update_failure(ctx, &failure) {
                Some(true) => {
                    self.update_failure = None;
                    self.begin_update(ctx);
                }
                Some(false) => self.update_failure = None,
                None => {}
            }
        }
    }

    /// Result of the relaunched version: confirmation plus the release notes
    /// carried in the verified manifest (localized, scrollable, plain text).
    fn draw_update_success(&self, ctx: &egui::Context, report: &UpdateReport) -> bool {
        let p = self.pal.clone();
        let lang = self.lang;
        let title = tr(lang, "update_success_title").to_string();
        let route = format!("v{}   →   v{}", report.from, report.to);
        let notes = report.notes.for_lang(lang).to_string();
        let mut dismiss = false;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::TITLE)).color(p.text))
            .id(Id::new("update_success_dialog"))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(456.0);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                    let painter = ui.painter();
                    painter.circle_filled(rect.center(), 24.0, p.success_tint);
                    painter.circle_stroke(rect.center(), 23.5, Stroke::new(1.0, p.success_border));
                    icons::check(painter, Rect::from_center_size(rect.center(), Vec2::splat(21.0)), p.success, 2.3);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.add_space(3.0);
                        ui.label(RichText::new(route.clone()).font(theme::font_readout(theme::scale::BODY)).color(p.accent_text));
                        ui.add_space(3.0);
                        ui.label(RichText::new(self.t("update_success_body")).font(theme::font(theme::scale::BODY)).color(p.text));
                    });
                });
                ui.add_space(20.0);
                ui.label(RichText::new(self.t("update_notes_heading")).font(theme::font(theme::scale::COMPACT)).color(p.muted));
                ui.add_space(5.0);
                egui::Frame::NONE
                    .fill(p.well)
                    .stroke(Stroke::new(1.0, p.line))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ScrollArea::vertical().id_salt("update_success_notes").max_height(286.0).auto_shrink([false, true]).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(notes.clone()).font(theme::font(theme::scale::BODY)).color(p.text)).wrap());
                        });
                    });
                ui.add_space(18.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let button = egui::Button::new(RichText::new(self.t("update_get_started")).font(theme::font(theme::scale::BODY)).color(p.on_accent))
                        .fill(p.accent)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(vec2(116.0, 36.0));
                    if ui.add(button).clicked() {
                        dismiss = true;
                    }
                });
            });
        if !dismiss && ctx.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Enter)) {
            dismiss = true;
        }
        dismiss
    }

    /// Failure result: says what happened, protects trust by naming the still
    /// running version, offers the raw technical detail and a retry.
    /// `Some(true)` = retry, `Some(false)` = dismiss.
    fn draw_update_failure(&self, ctx: &egui::Context, failure: &UpdateFailure) -> Option<bool> {
        let p = self.pal.clone();
        let lang = self.lang;
        let title = tr(lang, "update_failed_title").to_string();
        let version = failure.version.clone().or_else(|| self.update_manifest.as_ref().map(|m| m.version.to_string())).unwrap_or_default();
        let body = tf(lang, "update_failed_body", &[("version", &format!("v{version}")), ("current", update::CURRENT_VERSION)]);
        let stage = match failure.stage {
            UpdateStage::Download => tr(lang, "update_failed_download"),
            UpdateStage::Install => tr(lang, "update_failed_install"),
            UpdateStage::Check => tr(lang, "version_tip_unavailable"),
        };
        let detail = failure.detail.clone();
        let mut outcome: Option<bool> = None;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::TITLE)).color(p.text))
            .id(Id::new("update_failure_dialog"))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(480.0);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
                    let painter = ui.painter();
                    painter.circle_filled(rect.center(), 22.0, p.danger_tint);
                    painter.circle_stroke(rect.center(), 21.5, Stroke::new(1.0, p.danger_border));
                    icons::alert(painter, Rect::from_center_size(rect.center(), Vec2::splat(21.0)), p.danger, 1.9);
                    ui.add_space(7.0);
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        ui.label(RichText::new(body.clone()).font(theme::font(theme::scale::BODY)).color(p.text));
                    });
                });
                ui.add_space(18.0);
                ui.label(RichText::new(stage).font(theme::font(theme::scale::COMPACT)).color(p.muted));
                ui.add_space(5.0);
                egui::Frame::NONE
                    .fill(p.well)
                    .stroke(Stroke::new(1.0, p.line))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ScrollArea::vertical().id_salt("update_failure_detail").max_height(132.0).auto_shrink([false, true]).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(detail.clone()).font(theme::font_mono(theme::scale::CAPTION)).color(p.muted)).wrap());
                        });
                    });
                ui.add_space(18.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let retry = egui::Button::new(RichText::new(self.t("update_retry")).font(theme::font(theme::scale::BODY)).color(p.on_accent))
                        .fill(p.accent)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(vec2(116.0, 36.0));
                    if ui.add(retry).clicked() {
                        outcome = Some(true);
                    }
                    ui.add_space(6.0);
                    let close = egui::Button::new(RichText::new(self.t("update_close")).font(theme::font(theme::scale::BODY)).color(p.text))
                        .fill(p.raised)
                        .stroke(Stroke::new(1.0, p.line_strong))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(vec2(88.0, 36.0));
                    if ui.add(close).clicked() {
                        outcome = Some(false);
                    }
                });
            });
        if outcome.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            outcome = Some(false);
        }
        outcome
    }
}