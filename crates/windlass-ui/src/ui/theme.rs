//! The Windlass tokens ([`crate::theme`]) as gpui-component's theme.
//!
//! The theme is built as a theme file (`ThemeConfig`) and installed as the
//! dark theme, so every color the widgets read comes from a token, and a
//! later switch to dark mode loads it again rather than the stock one. Every
//! color key is set: one left out would fall back to the stock dark theme's
//! hue (`tests::only_token_colors` checks).

use std::rc::Rc;

use gpui::App;
use gpui_component::{Theme, ThemeConfig, ThemeMode};
use serde_json::{Map, Value, json};

use crate::theme::{self as t, Hex};

/// The name the theme is registered under.
pub(crate) const THEME_NAME: &str = "Windlass";

/// A token at `opacity`, as `#RRGGBBAA`.
fn alpha(hex: Hex, opacity: f32) -> String {
    let a = (opacity.clamp(0., 1.) * 255.).round() as u32;
    format!("#{:06X}{a:02X}", hex.0)
}

/// Every color key of a theme file, mapped to a token.
fn colors() -> Map<String, Value> {
    let solid: &[(&str, Hex)] = &[
        // Ground and text.
        ("background", t::BG),
        ("foreground", t::TEXT),
        ("border", t::HAIRLINE),
        ("input.border", t::BORDER),
        ("ring", t::ACCENT),
        ("caret", t::ACCENT),
        ("muted.background", t::SURFACE),
        ("muted.foreground", t::TEXT_3),
        ("accent.background", t::RAISED),
        ("accent.foreground", t::TEXT),
        ("accordion.background", t::BG),
        ("popover.background", t::SURFACE),
        ("popover.foreground", t::TEXT),
        ("group_box.background", t::SURFACE),
        ("group_box.foreground", t::TEXT),
        ("group_box.title.foreground", t::TEXT_2),
        ("description_list.label.background", t::SURFACE),
        ("description_list.label.foreground", t::TEXT_3),
        ("window.border", t::HAIRLINE),
        // Primary is the accent.
        ("primary.background", t::ACCENT),
        ("primary.foreground", t::ACCENT_FG),
        ("button.primary.background", t::ACCENT),
        ("button.primary.foreground", t::ACCENT_FG),
        // Secondary and the default button: quiet surfaces.
        ("secondary.background", t::SURFACE),
        ("secondary.hover.background", t::RAISED),
        ("secondary.active.background", t::RAISED),
        ("secondary.foreground", t::TEXT),
        ("button.background", t::SURFACE),
        ("button.hover.background", t::RAISED),
        ("button.active.background", t::RAISED),
        ("button.foreground", t::TEXT),
        ("button.secondary.background", t::SURFACE),
        ("button.secondary.hover.background", t::RAISED),
        ("button.secondary.active.background", t::RAISED),
        ("button.secondary.foreground", t::TEXT),
        // States: solid for marks, soft for buttons.
        ("danger.background", t::DANGER),
        ("danger.hover.background", t::DANGER),
        ("danger.active.background", t::DANGER),
        ("danger.foreground", t::BG),
        ("button.danger.background", t::DANGER_SOFT_BG),
        ("button.danger.hover.background", t::DANGER_SOFT_BORDER),
        ("button.danger.active.background", t::DANGER_SOFT_BORDER),
        ("button.danger.foreground", t::DANGER_SOFT_TEXT),
        ("success.background", t::SUCCESS),
        ("success.hover.background", t::SUCCESS),
        ("success.active.background", t::SUCCESS),
        ("success.foreground", t::BG),
        ("button.success.background", t::SUCCESS_SOFT_BG),
        ("button.success.hover.background", t::SUCCESS_SOFT_BORDER),
        ("button.success.active.background", t::SUCCESS_SOFT_BORDER),
        ("button.success.foreground", t::SUCCESS_SOFT_TEXT),
        // Warnings wear the accent: there is no amber.
        ("warning.background", t::ACCENT),
        ("warning.hover.background", t::ACCENT),
        ("warning.active.background", t::ACCENT),
        ("warning.foreground", t::ACCENT_FG),
        ("button.warning.background", t::ACCENT_SOFT_BG),
        ("button.warning.hover.background", t::ACCENT_SOFT_BORDER),
        ("button.warning.active.background", t::ACCENT_SOFT_BORDER),
        ("button.warning.foreground", t::ACCENT),
        // Info is neutral: there is no blue.
        ("info.background", t::TEXT_2),
        ("info.hover.background", t::TEXT_2),
        ("info.active.background", t::TEXT_2),
        ("info.foreground", t::BG),
        ("button.info.background", t::SURFACE),
        ("button.info.hover.background", t::RAISED),
        ("button.info.active.background", t::RAISED),
        ("button.info.foreground", t::TEXT),
        // Links.
        ("link", t::TEXT),
        ("link.hover", t::ACCENT),
        ("link.active", t::ACCENT),
        // Lists and tables: no stripes, hairline rows.
        ("list.background", t::BG),
        ("list.even.background", t::BG),
        ("list.head.background", t::BG),
        ("list.hover.background", t::HOVER),
        ("list.active.background", t::RAISED),
        ("list.active.border", t::RAISED),
        ("list.highlight.foreground", t::ACCENT),
        ("table.background", t::BG),
        ("table.even.background", t::BG),
        ("table.head.background", t::BG),
        ("table.head.foreground", t::TEXT_3),
        ("table.foot.background", t::BG),
        ("table.foot.foreground", t::TEXT_3),
        ("table.hover.background", t::HOVER),
        ("table.active.background", t::RAISED),
        ("table.active.border", t::RAISED),
        ("table.row.border", t::HAIRLINE_SOFT),
        // Chrome.
        ("sidebar.background", t::BG),
        ("sidebar.foreground", t::TEXT_2),
        ("sidebar.border", t::HAIRLINE),
        ("sidebar.accent.background", t::RAISED),
        ("sidebar.accent.foreground", t::TEXT),
        ("sidebar.primary.background", t::ACCENT),
        ("sidebar.primary.foreground", t::ACCENT_FG),
        ("title_bar.background", t::BG),
        ("title_bar.border", t::HAIRLINE),
        ("status_bar.background", t::BG),
        ("status_bar.border", t::HAIRLINE),
        ("tab.background", t::BG),
        ("tab.foreground", t::TEXT_3),
        ("tab.active.background", t::BG),
        ("tab.active.foreground", t::TEXT),
        ("tab_bar.background", t::BG),
        ("tab_bar.segmented.background", t::SURFACE),
        ("scrollbar.thumb.background", t::BORDER_STRONG),
        ("scrollbar.thumb.hover.background", t::TEXT_3),
        // Controls.
        ("progress.bar.background", t::ACCENT),
        ("skeleton.background", t::SURFACE),
        ("slider.background", t::ACCENT),
        ("slider.thumb.background", t::TEXT),
        ("switch.background", t::BORDER_STRONG),
        ("switch.thumb.background", t::TEXT),
        ("drag.border", t::ACCENT),
        // Charts.
        ("chart.1", t::ACCENT),
        ("chart.2", t::TEXT_2),
        ("chart.3", t::SUCCESS),
        ("chart.4", t::DANGER),
        ("chart.5", t::TEXT_3),
        ("chart.bullish", t::SUCCESS),
        ("chart.bearish", t::DANGER),
        ("chart.grid", t::HAIRLINE),
        // The base palette, for widgets that pick a hue by name: red and
        // green are the states, yellow the accent, the rest neutral.
        ("base.red", t::DANGER),
        ("base.red.light", t::DANGER_SOFT_BG),
        ("base.green", t::SUCCESS),
        ("base.green.light", t::SUCCESS_SOFT_BG),
        ("base.yellow", t::ACCENT),
        ("base.yellow.light", t::ACCENT_SOFT_BG),
        ("base.blue", t::TEXT_2),
        ("base.blue.light", t::RAISED),
        ("base.cyan", t::TEXT_2),
        ("base.cyan.light", t::RAISED),
        ("base.magenta", t::TEXT_3),
        ("base.magenta.light", t::RAISED),
    ];
    let tinted: &[(&str, String)] = &[
        ("primary.hover.background", alpha(t::ACCENT, 0.9)),
        ("primary.active.background", alpha(t::ACCENT, 0.8)),
        ("button.primary.hover.background", alpha(t::ACCENT, 0.9)),
        ("button.primary.active.background", alpha(t::ACCENT, 0.8)),
        ("selection.background", alpha(t::ACCENT, 0.28)),
        ("drop_target.background", alpha(t::ACCENT, 0.1)),
        ("scrollbar.background", alpha(t::BG, 0.)),
        ("overlay", alpha(t::BG, 0.7)),
    ];
    solid
        .iter()
        .map(|(key, hex)| ((*key).to_owned(), Value::String(hex.css())))
        .chain(
            tinted
                .iter()
                .map(|(key, value)| ((*key).to_owned(), Value::String(value.clone()))),
        )
        .collect()
}

/// The code views' colors: keys bright, strings warm, punctuation and
/// plain text secondary, comments dim.
fn highlight() -> Value {
    let syntax: &[(Hex, &[&str])] = &[
        (
            t::SYNTAX_KEY,
            &[
                "attribute",
                "constructor",
                "function",
                "property",
                "tag",
                "title",
                "type",
                "variable",
                "variable.special",
                "label",
                "boolean",
                "constant",
                "number",
                "enum",
                "variant",
                "keyword",
                "link_text",
                "emphasis",
                "emphasis.strong",
            ],
        ),
        (
            t::SYNTAX_STRING,
            &[
                "string",
                "string.escape",
                "string.regex",
                "string.special",
                "string.special.symbol",
                "text.literal",
                "text.code.span",
                "link_uri",
            ],
        ),
        (
            t::SYNTAX_PLAIN,
            &[
                "primary",
                "punctuation",
                "punctuation.bracket",
                "punctuation.delimiter",
                "punctuation.list_marker",
                "punctuation.special",
                "operator",
                "embedded",
                "preproc",
            ],
        ),
        (
            t::SYNTAX_COMMENT,
            &[
                "comment",
                "comment.doc",
                "tag.doctype",
                "predictive",
                "hint",
            ],
        ),
    ];
    let syntax: Map<String, Value> = syntax
        .iter()
        .flat_map(|(hex, names)| {
            names
                .iter()
                .map(move |name| ((*name).to_owned(), json!({ "color": hex.css() })))
        })
        .collect();
    let editor: &[(&str, Hex)] = &[
        ("editor.background", t::BG),
        ("editor.foreground", t::SYNTAX_PLAIN),
        ("editor.gutter.background", t::BG),
        ("editor.active_line.background", t::HOVER),
        ("editor.line_number", t::TEXT_3),
        ("editor.active_line_number", t::TEXT_2),
        ("editor.invisible", t::BORDER_STRONG),
        ("error", t::DANGER),
        ("error.background", t::DANGER_SOFT_BG),
        ("error.border", t::DANGER_SOFT_BORDER),
        ("warning", t::ACCENT),
        ("warning.background", t::ACCENT_SOFT_BG),
        ("warning.border", t::ACCENT_SOFT_BORDER),
        ("info", t::TEXT_2),
        ("info.background", t::SURFACE),
        ("info.border", t::BORDER),
        ("success", t::SUCCESS),
        ("success.background", t::SUCCESS_SOFT_BG),
        ("success.border", t::SUCCESS_SOFT_BORDER),
        ("hint", t::TEXT_3),
        ("hint.background", t::SURFACE),
        ("hint.border", t::BORDER),
        ("created", t::SUCCESS),
        ("modified", t::ACCENT),
        ("deleted", t::DANGER),
    ];
    let mut style: Map<String, Value> = editor
        .iter()
        .map(|(key, hex)| ((*key).to_owned(), Value::String(hex.css())))
        .collect();
    style.insert("syntax".to_owned(), Value::Object(syntax));
    Value::Object(style)
}

/// The whole theme file. `fonts` says whether the bundled fonts registered;
/// without them the system fonts stay.
pub(crate) fn config(fonts: bool) -> Option<ThemeConfig> {
    let mut file = json!({
        "name": THEME_NAME,
        "mode": "dark",
        "is_default": true,
        "font.size": f32::from(t::REM),
        "mono_font.size": f32::from(t::TEXT_MONO),
        "radius": f32::from(t::RADIUS) as usize,
        "radius.lg": f32::from(t::RADIUS_LG) as usize,
        "shadow": false,
        "colors": colors(),
        "highlight": highlight(),
    });
    if fonts && let Some(map) = file.as_object_mut() {
        map.insert("font.family".into(), t::FONT_FAMILY.into());
        map.insert("mono_font.family".into(), t::MONO_FONT_FAMILY.into());
    }
    serde_json::from_value(file).ok()
}

/// Registers the fonts and makes the Windlass theme the current one. Call
/// after `gpui_component::init`.
pub(crate) fn apply(cx: &mut App) {
    let fonts = t::register_fonts(cx);
    let Some(config) = config(fonts) else {
        // The file is ours and fixed; `tests::config_parses` keeps it valid.
        // Should it ever fail, the stock dark theme is still usable.
        Theme::change(ThemeMode::Dark, None, cx);
        return;
    };
    let config = Rc::new(config);
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| theme.apply_config(&config));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use gpui::{Hsla, TestAppContext};
    use gpui_component::ActiveTheme as _;

    use super::*;

    #[test]
    fn config_parses() {
        assert!(config(true).is_some());
        assert!(config(false).is_some());
    }

    /// The opaque token colors (the RGB part only).
    fn token_rgbs() -> BTreeSet<String> {
        [
            t::BG,
            t::SURFACE,
            t::RAISED,
            t::HOVER,
            t::HAIRLINE,
            t::HAIRLINE_SOFT,
            t::BORDER,
            t::BORDER_STRONG,
            t::TEXT,
            t::TEXT_2,
            t::TEXT_3,
            t::ACCENT,
            t::ACCENT_FG,
            t::ACCENT_SOFT_BG,
            t::ACCENT_SOFT_BORDER,
            t::DANGER,
            t::DANGER_SOFT_BG,
            t::DANGER_SOFT_BORDER,
            t::DANGER_SOFT_TEXT,
            t::SUCCESS,
            t::SUCCESS_SOFT_BG,
            t::SUCCESS_SOFT_BORDER,
            t::SUCCESS_SOFT_TEXT,
            t::SYNTAX_STRING,
        ]
        .into_iter()
        .map(|hex| rgb_of(hex.hsla()))
        .collect()
    }

    fn rgb_of(color: Hsla) -> String {
        let rgba = color.to_rgb();
        let byte = |c: f32| (c * 255.).round() as u8;
        format!(
            "#{:02X}{:02X}{:02X}",
            byte(rgba.r),
            byte(rgba.g),
            byte(rgba.b)
        )
    }

    #[gpui::test]
    fn only_token_colors(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            apply(cx);
        });
        cx.read(|cx| {
            let theme = cx.theme();
            assert_eq!(theme.theme_name().as_ref(), THEME_NAME);
            assert_eq!(theme.font_size, t::REM);
            assert_eq!(theme.radius, t::RADIUS);
            assert_eq!(
                theme.highlight_theme.style.editor_background,
                Some(t::BG.hsla())
            );
            let allowed = token_rgbs();
            let colors = serde_json::to_value(theme.colors).expect("colors serialize");
            let fields = colors.as_object().cloned().expect("an object");
            assert!(fields.len() > 100, "every ThemeColor field is checked");
            for (field, value) in fields {
                let color: Hsla = serde_json::from_value(value).expect("a color");
                // A fully transparent color has no visible hue.
                if color.a == 0. {
                    continue;
                }
                let rgb = rgb_of(color);
                assert!(
                    allowed.contains(&rgb),
                    "`{field}` is {rgb}, not a Windlass token"
                );
            }
        });
    }
}
