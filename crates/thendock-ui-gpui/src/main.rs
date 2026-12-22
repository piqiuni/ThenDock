#![forbid(unsafe_code)]

use std::{fs::OpenOptions, io::Write, path::PathBuf};

use gpui::{
    App, Bounds, Context, Entity, Window, WindowBounds, WindowOptions, div, img, prelude::*, px,
    rgb, size,
};
use gpui_component::{
    Root,
    button::Button,
    input::{Input, InputEvent, InputState},
    theme::{Theme, ThemeMode},
};
use gpui_platform::application;

const DEFAULT_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/gate-fixture.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateTheme {
    Light,
    Dark,
}

struct GateOptions {
    zoom_percent: u16,
    theme: GateTheme,
    fixture: PathBuf,
    gate_log: Option<PathBuf>,
    window_width: f32,
    window_height: f32,
}

impl Default for GateOptions {
    fn default() -> Self {
        Self {
            zoom_percent: 100,
            theme: GateTheme::Light,
            fixture: PathBuf::from(DEFAULT_FIXTURE),
            gate_log: None,
            window_width: 1120.0,
            window_height: 860.0,
        }
    }
}

struct GatePrototype {
    input: Entity<InputState>,
    options: GateOptions,
    _input_subscription: gpui::Subscription,
}

impl GatePrototype {
    fn new(options: GateOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("使用微软拼音输入中文，例如 zhongwen")
        });
        let gate_log = options.gate_log.clone();
        let input_subscription = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(path) = gate_log.as_deref() {
                    let value = input.read(cx).value();
                    let record = format!(
                        "{len}:{hex}",
                        len = value.len(),
                        hex = hex_bytes(value.as_bytes())
                    );
                    let _ = append_gate_log(path, &record);
                }
                cx.notify();
            }
        });
        Self {
            input,
            options,
            _input_subscription: input_subscription,
        }
    }

    fn set_zoom(&mut self, zoom_percent: u16, cx: &mut Context<Self>) {
        self.options.zoom_percent = zoom_percent;
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.options.theme = match self.options.theme {
            GateTheme::Light => GateTheme::Dark,
            GateTheme::Dark => GateTheme::Light,
        };
        let mode = match self.options.theme {
            GateTheme::Light => ThemeMode::Light,
            GateTheme::Dark => ThemeMode::Dark,
        };
        Theme::change(mode, None, cx);
        cx.notify();
    }

    fn zoom_button(
        &self,
        cx: &mut Context<Self>,
        zoom_percent: u16,
        label: &'static str,
    ) -> Button {
        let entity = cx.entity().downgrade();
        Button::new(format!("zoom-{zoom_percent}"))
            .label(label)
            .compact()
            .on_click(move |_, _, cx| {
                entity
                    .update(cx, |this, cx| this.set_zoom(zoom_percent, cx))
                    .ok();
            })
    }
}

fn append_gate_log(path: &std::path::Path, value: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(value.as_bytes())?;
    file.write_all(b"\n")
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

impl Render for GatePrototype {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (background, foreground, muted, panel, border) = match self.options.theme {
            GateTheme::Light => (
                rgb(0xf4f6f8),
                rgb(0x14213d),
                rgb(0x5b6472),
                rgb(0xffffff),
                rgb(0xc9d1dc),
            ),
            GateTheme::Dark => (
                rgb(0x101722),
                rgb(0xf1f5f9),
                rgb(0xa8b3c2),
                rgb(0x182231),
                rgb(0x334155),
            ),
        };
        let entity = cx.entity().downgrade();
        let theme_button = Button::new("theme-toggle")
            .label(match self.options.theme {
                GateTheme::Light => "切换到深色",
                GateTheme::Dark => "切换到浅色",
            })
            .on_click(move |_, _, cx| {
                entity.update(cx, |this, cx| this.toggle_theme(cx)).ok();
            });
        let scaled_width = px(640.0 * f32::from(self.options.zoom_percent) / 100.0);
        let scaled_height = px(360.0 * f32::from(self.options.zoom_percent) / 100.0);
        let input_value = self.input.read(cx).value();

        div()
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().text_2xl().child("ThenDock GPUI Go / No-Go"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child("中文 IME · 中文字体 · 合成 PNG 缩放 · DPI"),
                            ),
                    )
                    .child(theme_button),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(panel)
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child("微软拼音组合输入 / IME"),
                    )
                    .child(Input::new(&self.input).cleanable(true))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(format!("当前文本（UTF-8 字节）：{}", input_value.len())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .child(format!("合成 PNG · {}%", self.options.zoom_percent)),
                    )
                    .child(self.zoom_button(cx, 100, "100%"))
                    .child(self.zoom_button(cx, 125, "125%"))
                    .child(self.zoom_button(cx, 150, "150%"))
                    .child(self.zoom_button(cx, 200, "200%")),
            )
            .child(
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(panel)
                    .child(
                        img(self.options.fixture.clone())
                            .w(scaled_width)
                            .h(scaled_height),
                    ),
            )
    }
}

fn parse_options<I>(args: I) -> GateOptions
where
    I: IntoIterator<Item = String>,
{
    let mut options = GateOptions::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fixture" => {
                if let Some(value) = args.next() {
                    options.fixture = PathBuf::from(value);
                }
            }
            "--gate-log" => {
                if let Some(value) = args.next() {
                    options.gate_log = Some(PathBuf::from(value));
                }
            }
            "--zoom" => {
                if let Some(value) = args.next().and_then(|value| value.parse::<u16>().ok())
                    && [100, 125, 150, 200].contains(&value)
                {
                    options.zoom_percent = value;
                }
            }
            "--theme" => {
                options.theme = match args.next().as_deref() {
                    Some("dark") => GateTheme::Dark,
                    _ => GateTheme::Light,
                };
            }
            "--window-width" => {
                if let Some(value) = args.next().and_then(|value| value.parse::<f32>().ok())
                    && (640.0..=3840.0).contains(&value)
                {
                    options.window_width = value;
                }
            }
            "--window-height" => {
                if let Some(value) = args.next().and_then(|value| value.parse::<f32>().ok())
                    && (480.0..=2160.0).contains(&value)
                {
                    options.window_height = value;
                }
            }
            "--help" | "-h" => {
                println!(
                    "thendock-ui-gpui [--zoom 100|125|150|200] [--theme light|dark] [--fixture PATH]"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    options
}

fn main() {
    let options = parse_options(std::env::args().skip(1));
    let initial_mode = match options.theme {
        GateTheme::Light => ThemeMode::Light,
        GateTheme::Dark => ThemeMode::Dark,
    };
    application().run(move |cx: &mut App| {
        gpui_component::init(cx);
        Theme::change(initial_mode, None, cx);

        let bounds = Bounds::centered(
            None,
            size(px(options.window_width), px(options.window_height)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("ThenDock GPUI Gate".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| GatePrototype::new(options, window, cx));
                let input = view.read(cx).input.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_gate_options_and_ignores_invalid_values() {
        let options = parse_options(
            [
                "--zoom",
                "200",
                "--theme",
                "dark",
                "--fixture",
                "synthetic.png",
                "--window-width",
                "1400",
                "--window-height",
                "900",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert_eq!(options.zoom_percent, 200);
        assert_eq!(options.theme, GateTheme::Dark);
        assert_eq!(options.fixture, PathBuf::from("synthetic.png"));
        assert_eq!(options.window_width, 1400.0);
        assert_eq!(options.window_height, 900.0);

        let invalid = parse_options(
            ["--zoom", "999", "--theme", "unknown"]
                .into_iter()
                .map(str::to_owned),
        );
        assert_eq!(invalid.zoom_percent, 100);
        assert_eq!(invalid.theme, GateTheme::Light);
    }

    #[test]
    fn checked_in_fixture_is_a_640_by_360_png() {
        let fixture = PathBuf::from(DEFAULT_FIXTURE);
        let bytes = std::fs::read(&fixture).expect("synthetic fixture must be readable");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&bytes[12..16], b"IHDR");
        let width = u32::from_be_bytes(bytes[16..20].try_into().expect("width field"));
        let height = u32::from_be_bytes(bytes[20..24].try_into().expect("height field"));
        assert_eq!((width, height), (640, 360));
        assert!(bytes.len() > 10_000);
    }
}
