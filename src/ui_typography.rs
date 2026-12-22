//! Shared type scale; native system faces are read for this process only.
//! Fontique selects the platform UI family (San Francisco on macOS and the
//! system UI family from DirectWrite on Windows) via the platform's font APIs.
//! No platform font is vendored, copied into the app, or copied into the repo.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontId, RichText, TextStyle};
use fontique::{
    Attributes, Collection, CollectionOptions, FontStyle, FontWeight, FontWidth, GenericFamily,
    QueryFamily, QueryStatus, SourceCache, SourceCacheOptions,
};
use std::sync::{Arc, OnceLock};

const NATIVE_REGULAR: &str = "calendar:system-ui-regular";
const NATIVE_SEMIBOLD: &str = "calendar:system-ui-semibold";
const SEMIBOLD_FAMILY: &str = "calendar-semibold";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextRole {
    Title,
    Section,
    Body,
    Emphasis,
    Meta,
    Tiny,
}

impl TextRole {
    pub const fn points(self) -> f32 {
        match self {
            Self::Title => 22.0,
            Self::Section => 14.0,
            Self::Body | Self::Emphasis => 13.0,
            Self::Meta => 12.0,
            Self::Tiny => 11.0,
        }
    }

    const fn is_semibold(self) -> bool {
        matches!(self, Self::Title | Self::Section | Self::Emphasis)
    }
}

/// A real weight via a native face or variable weight axis; egui .strong()
/// affects color but does not request a heavier font.
pub fn font(role: TextRole) -> FontId {
    let family = if role.is_semibold() {
        FontFamily::Name(SEMIBOLD_FAMILY.into())
    } else {
        FontFamily::Proportional
    };
    FontId::new(role.points(), family)
}

pub fn text(role: TextRole, label: impl Into<String>) -> RichText {
    RichText::new(label).font(font(role))
}

pub(crate) fn install(context: &egui::Context) {
    context.set_fonts(font_definitions());
    context.all_styles_mut(|style| {
        style
            .text_styles
            .insert(TextStyle::Heading, font(TextRole::Title));
        style
            .text_styles
            .insert(TextStyle::Body, font(TextRole::Body));
        style
            .text_styles
            .insert(TextStyle::Button, font(TextRole::Body));
        style
            .text_styles
            .insert(TextStyle::Small, font(TextRole::Meta));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.0));
        style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        style.spacing.indent = 14.0;
        // Floating handles remain interactive at their edges even when not painted.
        style.spacing.scroll.foreground_color = false;
        style.spacing.scroll.dormant_handle_opacity = 0.0;
        style.spacing.scroll.active_handle_opacity = 0.0;
        style.spacing.scroll.active_background_opacity = 0.0;
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
    });
    let reveal_id = egui::Id::unique("calendar-scroll-reveal");
    context.on_begin_pass(
        "calendar_scroll_visibility",
        Arc::new(move |ui| {
            let (now, scrolling) = ui.input(|input| (input.time, input.is_scrolling()));
            let viewport_id = reveal_id.with(ui.ctx().viewport_id());
            let deadline = ui.data_mut(|data| {
                if scrolling {
                    let deadline = now + 0.5;
                    data.insert_temp(viewport_id, deadline);
                    deadline
                } else {
                    data.get_temp::<f64>(viewport_id).unwrap_or(now)
                }
            });
            let showing = now < deadline;
            let opacity = if showing { 0.82 } else { 0.0 };
            // Root children inherit this style; independent Areas read the
            // same value from the active context style.
            ui.spacing_mut().scroll.active_handle_opacity = opacity;
            let theme = ui.ctx().theme();
            if ui
                .ctx()
                .style_of(theme)
                .spacing
                .scroll
                .active_handle_opacity
                != opacity
            {
                ui.ctx().style_mut_of(theme, |style| {
                    style.spacing.scroll.active_handle_opacity = opacity;
                });
            }
            if showing {
                ui.request_repaint_after(std::time::Duration::from_secs_f64(deadline - now));
            }
        }),
    );
}

fn font_definitions() -> FontDefinitions {
    static DEFINITIONS: OnceLock<FontDefinitions> = OnceLock::new();
    DEFINITIONS.get_or_init(platform_font_definitions).clone()
}

fn platform_font_definitions() -> FontDefinitions {
    let mut definitions = FontDefinitions::default();
    let mut fonts = Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    });
    let mut source_cache = SourceCache::new(SourceCacheOptions::default());
    let regular = match_system_face(&mut fonts, &mut source_cache, 400.0);
    let heavier = match_system_face(&mut fonts, &mut source_cache, 600.0);
    if let Some(regular) = regular {
        definitions
            .font_data
            .insert(NATIVE_REGULAR.to_owned(), Arc::new(regular));
        definitions
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, NATIVE_REGULAR.to_owned());
    }
    let mut semibold = definitions.families[&FontFamily::Proportional].clone();
    if let Some(heavier) = heavier {
        definitions
            .font_data
            .insert(NATIVE_SEMIBOLD.to_owned(), Arc::new(heavier));
        semibold.insert(0, NATIVE_SEMIBOLD.to_owned());
    }
    definitions
        .families
        .insert(FontFamily::Name(SEMIBOLD_FAMILY.into()), semibold);
    definitions
}

fn match_system_face(
    fonts: &mut Collection,
    source_cache: &mut SourceCache,
    weight: f32,
) -> Option<FontData> {
    match_family(fonts, source_cache, GenericFamily::SystemUi, weight)
        .or_else(|| match_family(fonts, source_cache, GenericFamily::SansSerif, weight))
}

fn match_family(
    fonts: &mut Collection,
    source_cache: &mut SourceCache,
    generic: GenericFamily,
    weight: f32,
) -> Option<FontData> {
    let mut query = fonts.query(source_cache);
    query.set_families([QueryFamily::Generic(generic)]);
    query.set_attributes(Attributes::new(
        FontWidth::NORMAL,
        FontStyle::Normal,
        FontWeight::new(weight),
    ));
    let mut face = None;
    query.matches_with(|matched| {
        let (bytes, _) = matched.blob.clone().into_raw_parts();
        let data = FontData::from_blob(bytes, matched.index);
        let mut tweak = data.tweak.clone();
        let axes = data.variation_axes();
        for axis in &axes {
            if axis.tag.to_be_bytes() == *b"wght" {
                tweak
                    .coords
                    .push(b"wght", weight.clamp(axis.range.min, axis.range.max));
            }
        }
        face = Some(data.tweak(tweak));
        QueryStatus::Stop
    });
    face
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::text::{Fonts, TextOptions, ViewportKey};

    #[test]
    fn scale_preserves_body_and_semibold_hierarchy() {
        assert_eq!(font(TextRole::Title).size, 22.0);
        assert_eq!(font(TextRole::Section).size, 14.0);
        assert_eq!(font(TextRole::Body).size, 13.0);
        assert_eq!(font(TextRole::Meta).size, 12.0);
        assert_eq!(font(TextRole::Tiny).size, 11.0);
        assert_eq!(
            font(TextRole::Section).family,
            font(TextRole::Emphasis).family
        );
        assert_ne!(font(TextRole::Title).family, font(TextRole::Body).family);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_system_faces_render_cyrillic_in_regular_and_semibold_without_fallback() {
        let installed = font_definitions();
        for (role, native_key) in [
            (TextRole::Body, NATIVE_REGULAR),
            (TextRole::Title, NATIVE_SEMIBOLD),
        ] {
            let font_id = font(role);
            assert_eq!(installed.families[&font_id.family][0], native_key);
            let mut face_only = FontDefinitions::empty();
            face_only.font_data.insert(
                native_key.to_owned(),
                installed.font_data[native_key].clone(),
            );
            face_only
                .families
                .insert(font_id.family.clone(), vec![native_key.to_owned()]);
            let options = TextOptions::default();
            let mut fonts = Fonts::new(options, face_only);
            fonts.begin_pass(options, ViewportKey::new(0));
            assert!(fonts.has_glyphs(&font_id, "Декабрь 2026 г. • Задачи: ёж, Ёлка, Й, Щ, №"));
        }
    }
}
