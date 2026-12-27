//! Dynamic dark/light theme palette, GTK CSS stylesheet, and Cairo rounded-card rendering.

use gtk::prelude::*;

pub const CARD_WIDTH: i32 = 680;
pub const PREVIEW_PANE_WIDTH: i32 = 316;
pub const PAD: i32 = 22;
pub const RADIUS: f64 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub fill: (f64, f64, f64),
    pub border: (f64, f64, f64, f64),
    pub title: &'static str,
    pub detail: &'static str,
    pub caret: &'static str,
    pub selected: &'static str,
    pub hover: &'static str,
    pub line: &'static str,
    pub preview_bg: &'static str,
}

pub fn palette_for(dark: bool) -> Palette {
    if dark {
        Palette {
            dark: true,
            fill: (32.0 / 255.0, 32.0 / 255.0, 34.0 / 255.0),
            border: (1.0, 1.0, 1.0, 32.0 / 255.0),
            title: "#f2f2f4",
            detail: "rgba(242, 242, 244, 0.55)",
            caret: "#f2f2f4",
            selected: "rgba(255, 255, 255, 0.141)",
            hover: "rgba(255, 255, 255, 0.063)",
            line: "rgba(255, 255, 255, 0.125)",
            preview_bg: "rgba(255, 255, 255, 0.045)",
        }
    } else {
        Palette {
            dark: false,
            fill: (246.0 / 255.0, 246.0 / 255.0, 248.0 / 255.0),
            border: (0.0, 0.0, 0.0, 28.0 / 255.0),
            title: "#1c1c1e",
            detail: "rgba(60, 60, 67, 0.62)",
            caret: "#1c1c1e",
            selected: "rgba(0, 0, 0, 0.110)",
            hover: "rgba(0, 0, 0, 0.055)",
            line: "rgba(0, 0, 0, 0.110)",
            preview_bg: "rgba(0, 0, 0, 0.04)",
        }
    }
}

pub fn palette() -> Palette {
    palette_for(prefers_dark())
}

pub fn prefers_dark() -> bool {
    if let Some(schema) = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup("org.gnome.desktop.interface", true))
    {
        if schema.has_key("color-scheme") {
            let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
            let scheme = settings.string("color-scheme");
            if scheme.contains("prefer-dark") {
                return true;
            }
            if scheme.contains("prefer-light") {
                return false;
            }
        }
    }
    if let Some(settings) = gtk::Settings::default() {
        if settings.is_gtk_application_prefer_dark_theme() {
            return true;
        }
        if settings
            .gtk_theme_name()
            .map(|name| name.to_lowercase().contains("dark"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub fn stylesheet(palette: &Palette) -> String {
    format!(
        r#"
        #spotlight, #root, #field, #results, #results row, #results-scroll, #results-scroll viewport, #results-scroll undershoot, #results-scroll overshoot, #results-footer, #query, #hint, #empty, #body, #preview-box, #preview-scroll, #preview-scroll viewport {{
            background-color: transparent;
            background-image: none;
            box-shadow: none;
            border: none;
            outline: none;
        }}
        #search-icon {{
            color: {detail};
        }}
        #query {{
            color: {title};
            font-size: 22px;
            min-height: 0;
            padding: 0;
            margin: 0;
            caret-color: {caret};
        }}
        #query text {{
            color: {title};
        }}
        #query selection {{
            background-color: rgba(10, 132, 255, 0.35);
            color: {title};
        }}
        #hint {{
            color: {detail};
            font-size: 22px;
            padding: 0;
            margin: 0;
        }}
        #query:focus {{
            border: none;
            box-shadow: none;
        }}
        separator {{
            background-color: {line};
            background-image: none;
            min-height: 1px;
            margin: 2px 16px 8px 16px;
            border: none;
        }}
        separator.vertical {{
            min-width: 1px;
            min-height: 0;
            margin: 4px 10px 12px 6px;
        }}
        #empty {{
            color: {detail};
            font-size: 13px;
            margin: 4px 20px 10px 20px;
        }}
        #results-scroll {{
            margin: 0 6px 6px 6px;
        }}
        #results-scroll scrollbar, #preview-scroll scrollbar {{
            background-color: transparent;
            border: none;
        }}
        #results-scroll scrollbar slider, #preview-scroll scrollbar slider {{
            min-width: 5px;
            min-height: 24px;
            border-radius: 99px;
            background-color: {line};
            margin: 2px;
        }}
        #results {{
            margin: 0;
        }}
        #results-footer {{
            margin: 0 18px 6px 18px;
        }}
        #results-footer label {{
            color: {detail};
            font-size: 11.5px;
        }}
        #results row {{
            border-radius: 10px;
            min-height: 50px;
            margin: 0;
            padding: 0;
        }}
        #results row:hover:not(:selected) {{
            background-color: {hover};
            background-image: none;
        }}
        #results row:selected,
        #results row:selected:focus {{
            background-color: {selected};
            background-image: none;
        }}
        #results label.title {{
            color: {title};
            font-size: 14px;
            font-weight: 600;
        }}
        #results label.detail {{
            color: {detail};
            font-size: 12px;
        }}
        #preview-frame {{
            background-color: {preview_bg};
            border-radius: 12px;
            padding: 8px;
        }}
        #preview-title {{
            color: {title};
            font-size: 13px;
            font-weight: 600;
        }}
        #preview-meta {{
            color: {detail};
            font-size: 11.5px;
        }}
        #preview-text {{
            color: {title};
            font-family: monospace;
            font-size: 11px;
        }}
        #mode-pill, #buffer-pill {{
            color: {detail};
            font-size: 11px;
            padding: 2px 8px;
            border-radius: 6px;
            background-color: {preview_bg};
        }}
        "#,
        title = palette.title,
        caret = palette.caret,
        detail = palette.detail,
        line = palette.line,
        hover = palette.hover,
        selected = palette.selected,
        preview_bg = palette.preview_bg,
    )
}

pub fn window_width(with_preview: bool) -> i32 {
    let base = CARD_WIDTH + PAD * 2;
    if with_preview {
        base + PREVIEW_PANE_WIDTH
    } else {
        base
    }
}

pub fn rounded_rect(context: &cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    let radius = radius.min(width / 2.0).min(height / 2.0).max(0.0);
    context.new_sub_path();
    context.arc(
        x + width - radius,
        y + radius,
        radius,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    context.arc(
        x + width - radius,
        y + height - radius,
        radius,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    context.arc(
        x + radius,
        y + height - radius,
        radius,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    context.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        3.0 * std::f64::consts::FRAC_PI_2,
    );
    context.close_path();
}

pub fn paint_card(
    widget: &gtk::ApplicationWindow,
    context: &cairo::Context,
    palette: Palette,
) {
    let width = f64::from(widget.allocated_width());
    let height = f64::from(widget.allocated_height());
    context.set_operator(cairo::Operator::Source);
    context.set_source_rgba(0.0, 0.0, 0.0, 0.0);
    let _ = context.paint();
    context.set_operator(cairo::Operator::Over);

    let pad = f64::from(PAD);
    let card_width = (width - pad * 2.0).max(1.0);
    let card_height = (height - pad * 2.0).max(1.0);
    for step in (1..=6).rev() {
        let spread = f64::from(step) * 3.0;
        let alpha = 0.045 * (7.0 - f64::from(step)) / 6.0;
        rounded_rect(
            context,
            pad - spread,
            pad - spread * 0.35,
            card_width + spread * 2.0,
            card_height + spread * 2.0,
            RADIUS + spread * 0.6,
        );
        context.set_source_rgba(0.0, 0.0, 0.0, alpha);
        let _ = context.fill();
    }

    rounded_rect(
        context,
        pad + 0.5,
        pad + 0.5,
        card_width - 1.0,
        card_height - 1.0,
        RADIUS,
    );
    context.set_source_rgb(palette.fill.0, palette.fill.1, palette.fill.2);
    let _ = context.fill_preserve();
    context.set_source_rgba(
        palette.border.0,
        palette.border.1,
        palette.border.2,
        palette.border.3,
    );
    context.set_line_width(1.0);
    let _ = context.stroke();
}
