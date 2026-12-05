use eframe::egui::{self, Color32};

use crate::config::ThemeMode;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ThemePalette {
    pub is_dark: bool,
    pub surface: Color32,
    pub ink: Color32,
    pub sub: Color32,
    pub faint: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub fill: Color32,
    pub code_bg: Color32,
    pub active_fill: Color32,
    pub active: Color32,
    pub ok: Color32,
    pub err: Color32,
    pub shadow: Color32,
    pub fs_action: f32,
    pub fs_body: f32,
    pub fs_trans: f32,
}

impl ThemePalette {
    #[cfg(test)]
    pub fn light_default() -> Self {
        Self::for_font_size(false, 16.0)
    }

    pub fn for_font_size(is_dark: bool, font_size: f32) -> Self {
        let effective = font_size.clamp(12.0, 20.0);
        let scale = effective / 16.0;
        let fs_body = (12.5 * scale).clamp(10.5, 16.0);
        let fs_action = (11.5 * scale).clamp(10.0, 15.0);

        if is_dark {
            Self {
                is_dark: true,
                surface: Color32::from_rgb(19, 21, 26),
                ink: Color32::from_rgb(241, 244, 249),
                sub: Color32::from_rgb(152, 161, 175),
                faint: Color32::from_rgb(102, 110, 125),
                line: Color32::from_rgb(40, 45, 55),
                line_strong: Color32::from_rgb(58, 65, 79),
                fill: Color32::from_rgb(29, 32, 40),
                code_bg: Color32::from_rgb(14, 16, 21),
                active_fill: Color32::from_rgb(28, 52, 96),
                active: Color32::from_rgb(108, 174, 255),
                ok: Color32::from_rgb(52, 211, 153),
                err: Color32::from_rgb(248, 113, 113),
                shadow: Color32::from_black_alpha(110),
                fs_action,
                fs_body,
                fs_trans: effective,
            }
        } else {
            Self {
                is_dark: false,
                surface: Color32::WHITE,
                ink: Color32::from_rgb(17, 24, 39),
                sub: Color32::from_rgb(100, 116, 139),
                faint: Color32::from_rgb(148, 163, 184),
                line: Color32::from_rgb(229, 233, 239),
                line_strong: Color32::from_rgb(214, 220, 229),
                fill: Color32::from_rgb(243, 245, 248),
                code_bg: Color32::from_rgb(241, 244, 248),
                active_fill: Color32::from_rgb(219, 234, 254),
                active: Color32::from_rgb(37, 99, 235),
                ok: Color32::from_rgb(16, 185, 129),
                err: Color32::from_rgb(239, 68, 68),
                shadow: Color32::from_black_alpha(28),
                fs_action,
                fs_body,
                fs_trans: effective,
            }
        }
    }

    pub fn strong_ink(&self) -> Color32 {
        if self.is_dark {
            Color32::WHITE
        } else {
            Color32::from_rgb(10, 14, 24)
        }
    }

    pub fn to_egui_visuals(self) -> egui::Visuals {
        let mut visuals = if self.is_dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.override_text_color = Some(self.ink);
        visuals.window_fill = self.surface;
        visuals.panel_fill = self.surface;
        visuals.extreme_bg_color = self.fill;
        visuals.window_stroke = egui::Stroke::new(1.0, self.line);
        visuals.widgets.noninteractive.bg_fill = self.surface;
        visuals.widgets.noninteractive.weak_bg_fill = self.fill;
        visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, self.ink);
        visuals.widgets.inactive.weak_bg_fill = self.fill;
        visuals.widgets.inactive.bg_fill = self.fill;
        visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, self.ink);
        visuals.widgets.hovered.weak_bg_fill = self.line;
        visuals.widgets.hovered.bg_fill = self.line;
        visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
        visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, self.ink);
        visuals.widgets.active.weak_bg_fill = self.line;
        visuals.widgets.active.bg_fill = self.line;
        visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, self.ink);
        visuals.selection.bg_fill = self.active_fill;
        visuals.selection.stroke = egui::Stroke::new(1.0, self.active);
        visuals
    }
}

pub(crate) fn theme_mode_label(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::System => "跟随系统",
        ThemeMode::Light => "浅色",
        ThemeMode::Dark => "深色",
    }
}

pub(crate) fn to_egui_theme_preference(mode: ThemeMode) -> egui::ThemePreference {
    match mode {
        ThemeMode::System => egui::ThemePreference::System,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::Dark => egui::ThemePreference::Dark,
    }
}

pub(crate) fn sync_theme_and_palette(
    ctx: &egui::Context,
    mode: ThemeMode,
    font_size: f32,
    last_mode: &mut Option<ThemeMode>,
    last_dark: &mut Option<bool>,
) -> ThemePalette {
    if *last_mode != Some(mode) {
        ctx.set_theme(to_egui_theme_preference(mode));
        *last_mode = Some(mode);
    }
    let resolved_theme = ctx.theme();
    let is_dark = resolved_theme == egui::Theme::Dark;
    let palette = ThemePalette::for_font_size(is_dark, font_size);
    if *last_dark != Some(is_dark) {
        ctx.set_visuals_of(resolved_theme, palette.to_egui_visuals());
        *last_dark = Some(is_dark);
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UIConfig;

    #[test]
    fn default_16px_light_palette_matches_legacy_constants() {
        let p = ThemePalette::for_font_size(false, UIConfig::default().effective_font_size());
        assert!(!p.is_dark);
        assert_eq!(p.surface, Color32::WHITE);
        assert_eq!(p.ink, Color32::from_rgb(17, 24, 39));
        assert_eq!(p.active, Color32::from_rgb(37, 99, 235));
        assert_eq!(p.fs_trans, 16.0);
        assert_eq!(p.fs_body, 12.5);
        assert_eq!(p.fs_action, 11.5);
    }

    #[test]
    fn dark_palette_and_font_scaling_clamp_properly() {
        let small = ThemePalette::for_font_size(true, 8.0);
        assert!(small.is_dark);
        assert_eq!(small.fs_trans, 12.0);
        assert!(small.fs_body >= 10.5);
        assert!(small.fs_action >= 10.0);
        assert_ne!(small.surface, Color32::WHITE);

        let large = ThemePalette::for_font_size(true, 24.0);
        assert_eq!(large.fs_trans, 20.0);
        assert_eq!(large.fs_body, 15.625);
        assert_eq!(large.fs_action, 14.375);
    }

    #[test]
    fn sync_theme_updates_egui_visuals_for_light_and_dark() {
        let ctx = egui::Context::default();
        let mut last_mode = None;
        let mut last_dark = None;

        let light = sync_theme_and_palette(&ctx, ThemeMode::Light, 16.0, &mut last_mode, &mut last_dark);
        assert!(!light.is_dark);
        assert_eq!(ctx.theme(), egui::Theme::Light);

        let dark = sync_theme_and_palette(&ctx, ThemeMode::Dark, 18.0, &mut last_mode, &mut last_dark);
        assert!(dark.is_dark);
        assert_eq!(dark.fs_trans, 18.0);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
    }
}
