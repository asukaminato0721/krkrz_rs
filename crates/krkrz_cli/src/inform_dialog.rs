//! A separate egui process presents modal `System.inform` dialogs independently
//! of the game event loop.
use anyhow::{Result, ensure};
use eframe::egui;
use krkrz_runtime::inform::InformDialog;
use std::{cell::Cell, rc::Rc};

const MAX_JSON_BYTES: usize = 16 << 20;

pub fn show(request: &InformDialog) -> Result<usize> {
    crate::input_dialog::run_process("--inform-dialog", request)
}

pub fn run_child() -> Result<()> {
    let request: InformDialog =
        crate::input_dialog::read_stdin_json(MAX_JSON_BYTES, "inform dialog")?;
    ensure!(
        !request.buttons.is_empty() && request.buttons.len() <= 16,
        "inform dialog requires 1..=16 buttons"
    );
    let selected = Rc::new(Cell::new(0usize));
    let output = selected.clone();
    let line_count = request.text.lines().count().max(1);
    let height = (110.0 + line_count as f32 * 22.0).clamp(160.0, 560.0);
    let viewport = egui::ViewportBuilder::default()
        .with_title(&request.title)
        .with_inner_size([460.0, height])
        .with_min_inner_size([320.0, 140.0]);
    crate::input_dialog::run_egui_app("krkrz-inform", viewport, true, move |_| {
        Box::new(InformApp {
            request,
            selected: output,
        })
    })?;
    crate::input_dialog::write_stdout_json(&selected.get(), MAX_JSON_BYTES, "inform dialog")
}

struct InformApp {
    request: InformDialog,
    selected: Rc<Cell<usize>>,
}

impl eframe::App for InformApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - 44.0).max(40.0))
                .show(ui, |ui| {
                    ui.label(&self.request.text);
                });
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                for (index, label) in self.request.buttons.iter().enumerate() {
                    if ui.button(label).clicked() {
                        self.selected.set(index);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
