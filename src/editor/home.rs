use std::path::PathBuf;

use eframe::egui::Ui;

#[derive(Default)]
pub struct Home {
    pub problem: Option<String>,
}

pub enum Choice {
    New(Option<(&'static str, f64, f64)>),
    Open(PathBuf),
    Browse,
}

impl Home {
    pub fn refresh(&mut self) {}
    pub fn show(&mut self, _: &mut Ui) -> Option<Choice> {
        None
    }
}
