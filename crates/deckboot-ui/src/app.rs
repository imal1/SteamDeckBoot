//! Minimal interactive `gpui-fast` window for the Milestone 0 SteamOS Gamescope PoC.

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Bounds, ClickEvent, Context, FocusHandle,
    Focusable, GpuSpecs, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    QuitMode, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, div, px, rgb, size,
};

use crate::banner;
use crate::focus::{
    ControlActionKind, FocusEffect, FocusItem, FocusItemKind, FocusState, InputEvent, InputSource,
    KeyCommand, SemanticAction, map_key_to_command,
};
use crate::gamepad::{GamepadListener, GamepadMessage, spawn_gamepad_listener};
use crate::runtime::{CliConfig, DisplayDiagnostics};

/// Launches the Milestone 0 `gpui-fast` PoC window and runs until exit or `--smoke-exit-ms`.
pub fn run_poc_app(config: CliConfig) -> ExitCode {
    let diagnostics = DisplayDiagnostics::from_env();
    println!("DECKBOOT_UI_START banner=\"{}\"", banner());
    println!(
        "DECKBOOT_UI_ENV session={} backend={} wayland={} x11={} gamescope={} wsi=\"{}\" steamdeck={} sdl_cfg={}",
        diagnostics.session_type,
        diagnostics.expected_backend.label(),
        diagnostics.wayland_display.as_deref().unwrap_or("<unset>"),
        diagnostics.x11_display.as_deref().unwrap_or("<unset>"),
        diagnostics.gamescope_detected,
        diagnostics.gamescope_wsi_status,
        diagnostics.steam_deck_env,
        diagnostics.has_sdl_controller_config,
    );

    let failed = Arc::new(AtomicBool::new(false));
    let failed_in_app = Arc::clone(&failed);
    let smoke_exit = config.smoke_exit;
    let fullscreen = config.fullscreen;

    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            let window_bounds = if fullscreen {
                WindowBounds::Fullscreen(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            };

            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from(
                        "DeckBoot Companion Manager — Milestone 0 Gamescope PoC",
                    )),
                    ..Default::default()
                }),
                focus: true,
                show: true,
                ..Default::default()
            };

            cx.activate(true);

            let open_task = cx.open_window(options, move |window, cx| {
                cx.new(|cx| PocView::new(window, cx, diagnostics, smoke_exit))
            });

            cx.spawn(async move |cx: &mut AsyncApp| {
                if let Err(err) = open_task.await {
                    eprintln!("DECKBOOT_UI_OPEN_ERROR: {err:#}");
                    failed_in_app.store(true, Ordering::Relaxed);
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    if failed.load(Ordering::Relaxed) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

struct PocView {
    focus_handle: FocusHandle,
    focus_state: FocusState,
    diagnostics: DisplayDiagnostics,
    gpu_specs: Option<GpuSpecs>,
    connected_gamepads: Vec<String>,
    gamepad_error: Option<String>,
    rendered_frames: u64,
    last_viewport: (f32, f32),
    last_scale_factor: f32,
    _gamepad_listener: GamepadListener,
    _gamepad_task: Task<()>,
    _smoke_task: Option<Task<()>>,
}

impl PocView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        diagnostics: DisplayDiagnostics,
        smoke_exit: Option<Duration>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let gpu_specs = window.gpu_specs();
        let viewport = window.viewport_size();
        let last_viewport = (f32::from(viewport.width), f32::from(viewport.height));
        let last_scale_factor = window.scale_factor();

        if let Some(specs) = &gpu_specs {
            println!(
                "DECKBOOT_UI_GPU device=\"{}\" driver=\"{}\" info=\"{}\" software={}",
                specs.device_name, specs.driver_name, specs.driver_info, specs.is_software_emulated
            );
        } else {
            println!("DECKBOOT_UI_GPU unavailable");
        }

        let (gamepad_listener, rx) = spawn_gamepad_listener();
        let gamepad_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok(msg) = rx.recv().await {
                let alive = this
                    .update(cx, |view, cx| {
                        view.handle_gamepad_message(msg, cx);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        let smoke_task = smoke_exit.map(|delay| {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |view, cx| {
                    println!(
                        "DECKBOOT_UI_SMOKE_OK frames={} backend=\"{}\" viewport={:.0}x{:.0} scale={:.2} gamepads={}",
                        view.rendered_frames,
                        view.diagnostics.expected_backend.label(),
                        view.last_viewport.0,
                        view.last_viewport.1,
                        view.last_scale_factor,
                        view.connected_gamepads.len(),
                    );
                    cx.quit();
                });
            })
        });

        Self {
            focus_handle,
            focus_state: FocusState::new_poc_default(),
            diagnostics,
            gpu_specs,
            connected_gamepads: Vec::new(),
            gamepad_error: None,
            rendered_frames: 0,
            last_viewport,
            last_scale_factor,
            _gamepad_listener: gamepad_listener,
            _gamepad_task: gamepad_task,
            _smoke_task: smoke_task,
        }
    }

    fn handle_gamepad_message(&mut self, msg: GamepadMessage, cx: &mut Context<Self>) {
        match msg {
            GamepadMessage::DevicesUpdated(names) => {
                println!(
                    "DECKBOOT_UI_GAMEPADS count={} devices={:?}",
                    names.len(),
                    names
                );
                self.connected_gamepads = names;
                self.gamepad_error = None;
            }
            GamepadMessage::Action { action, detail } => {
                let effect =
                    self.focus_state
                        .apply(InputEvent::new(InputSource::Gamepad, action, detail));
                if effect == FocusEffect::ExitRequested {
                    println!("DECKBOOT_UI_EXIT reason=\"gamepad-exit-card\"");
                    cx.quit();
                }
            }
            GamepadMessage::QuitRequested { detail } => {
                println!("DECKBOOT_UI_EXIT reason=\"gamepad-start\" detail=\"{detail}\"");
                cx.quit();
            }
            GamepadMessage::InitError(err) => {
                eprintln!("DECKBOOT_UI_GAMEPAD_ERROR: {err}");
                self.gamepad_error = Some(err);
            }
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let Some(cmd) = map_key_to_command(key) else {
            return;
        };

        match cmd {
            KeyCommand::Quit => {
                println!("DECKBOOT_UI_EXIT reason=\"keyboard-quit\" key=\"{key}\"");
                cx.quit();
            }
            KeyCommand::Action(action) => {
                let effect = self.focus_state.apply(InputEvent::new(
                    InputSource::Keyboard,
                    action,
                    format!("Key({key})"),
                ));
                match effect {
                    FocusEffect::ExitRequested => {
                        println!("DECKBOOT_UI_EXIT reason=\"keyboard-exit-card\"");
                        cx.quit();
                    }
                    FocusEffect::BackAtRoot if key.eq_ignore_ascii_case("escape") => {
                        println!("DECKBOOT_UI_EXIT reason=\"keyboard-escape-at-root\"");
                        cx.quit();
                    }
                    _ => {}
                }
                cx.notify();
            }
        }
    }

    fn handle_card_click(
        &mut self,
        index: usize,
        _ev: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let title = self
            .focus_state
            .items()
            .get(index)
            .map_or("Unknown", |item| item.title);

        let effect = self.focus_state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(index),
            format!("Tap/Click {title}"),
        ));
        if effect == FocusEffect::ExitRequested {
            println!("DECKBOOT_UI_EXIT reason=\"pointer-exit-card\"");
            cx.quit();
        }
        cx.notify();
    }

    fn render_card(&self, idx: usize, item: &FocusItem, cx: &mut Context<Self>) -> AnyElement {
        let is_focused = self.focus_state.focused_index() == idx;
        let is_confirmed = self.focus_state.confirmed_index() == Some(idx);

        let (badge_text, detail_meta) = match item.kind {
            FocusItemKind::BootTarget { loader, media } => {
                (media, Some(format!("Loader: {loader}  ·  {media}")))
            }
            FocusItemKind::FirmwareSetup => ("UEFI OsIndications", None),
            FocusItemKind::Control(ControlActionKind::ClearLog) => ("Diagnostics Reset", None),
            FocusItemKind::Control(ControlActionKind::Exit) => ("Clean Shutdown", None),
        };

        let bg_color = if is_focused {
            rgb(0x1f364d)
        } else if matches!(item.kind, FocusItemKind::Control(ControlActionKind::Exit)) {
            rgb(0x2c1b22)
        } else {
            rgb(0x18212b)
        };

        let border_color = if is_focused {
            rgb(0x4cc2ff)
        } else if is_confirmed {
            rgb(0x38d39f)
        } else {
            rgb(0x2d3a49)
        };

        div()
            .id(("poc-card", idx))
            .flex_1()
            .flex()
            .flex_col()
            .justify_between()
            .gap_2()
            .p_4()
            .rounded_lg()
            .border_2()
            .border_color(border_color)
            .bg(bg_color)
            .cursor_pointer()
            .on_click(cx.listener(move |this, ev, window, cx| {
                this.handle_card_click(idx, ev, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(0xf4f7fb))
                            .child(item.title),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .bg(if is_confirmed {
                                rgb(0x154d3b)
                            } else if is_focused {
                                rgb(0x155275)
                            } else {
                                rgb(0x24303e)
                            })
                            .text_color(if is_confirmed {
                                rgb(0x7ef2c8)
                            } else if is_focused {
                                rgb(0x9be2ff)
                            } else {
                                rgb(0x9fb0c3)
                            })
                            .child(if is_confirmed {
                                "CONFIRMED"
                            } else if is_focused {
                                "FOCUSED"
                            } else {
                                badge_text
                            }),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8c7d9))
                    .child(item.subtitle),
            )
            .children(detail_meta.map(|meta| {
                div()
                    .text_xs()
                    .text_color(rgb(0x88a2bd))
                    .child(meta)
                    .into_any_element()
            }))
            .into_any_element()
    }
}

impl Focusable for PocView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PocView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered_frames += 1;
        let viewport = window.viewport_size();
        self.last_viewport = (f32::from(viewport.width), f32::from(viewport.height));
        self.last_scale_factor = window.scale_factor();

        let gpu_label = match &self.gpu_specs {
            Some(specs) => format!(
                "{} ({}{})",
                specs.device_name,
                specs.driver_name,
                if specs.is_software_emulated {
                    ", SOFTWARE"
                } else {
                    ""
                }
            ),
            None => "Unavailable (Headless / Fallback)".to_string(),
        };

        let gamepad_label = if let Some(err) = &self.gamepad_error {
            format!("gilrs error: {err}")
        } else if self.connected_gamepads.is_empty() {
            "None detected yet (connect or check Steam Input Gamepad template)".to_string()
        } else {
            self.connected_gamepads.join(" | ")
        };

        let row0_items: Vec<(usize, FocusItem)> = self
            .focus_state
            .items()
            .iter()
            .enumerate()
            .filter(|(_, item)| item.row == 0)
            .map(|(i, item)| (i, item.clone()))
            .collect();

        let row1_items: Vec<(usize, FocusItem)> = self
            .focus_state
            .items()
            .iter()
            .enumerate()
            .filter(|(_, item)| item.row == 1)
            .map(|(i, item)| (i, item.clone()))
            .collect();

        let recent_logs: Vec<String> = self
            .focus_state
            .event_log()
            .iter()
            .rev()
            .take(6)
            .map(|entry| {
                format!(
                    "#{:02} [{}] {} ({}) -> {}",
                    entry.seq,
                    entry.source.label(),
                    entry.action.label(),
                    entry.detail,
                    entry.summary
                )
            })
            .collect();

        let counters_line = format!(
            "Gamepad (gilrs): {}   |   Keyboard: {}   |   Pointer/Touch: {}",
            self.focus_state.source_count(InputSource::Gamepad),
            self.focus_state.source_count(InputSource::Keyboard),
            self.focus_state.source_count(InputSource::Pointer)
                + self.focus_state.source_count(InputSource::Touch),
        );

        let env_line = format!(
            "Session: {}  ·  Backend: {}  ·  Viewport: {:.0}x{:.0} @ {:.2}x  ·  Gamescope: {}  ·  WSI: {}  ·  SteamDeck: {}",
            self.diagnostics.session_type,
            self.diagnostics.expected_backend.label(),
            self.last_viewport.0,
            self.last_viewport.1,
            self.last_scale_factor,
            if self.diagnostics.gamescope_detected {
                "YES"
            } else {
                "NO"
            },
            self.diagnostics.gamescope_wsi_status,
            if self.diagnostics.steam_deck_env {
                "1"
            } else {
                "unset"
            },
        );

        let confirmation_banner = match self.focus_state.confirmed_item() {
            Some(item) => format!(
                "ACTIVE SELECTION: {} — Read-only Milestone 0 PoC (press B / Esc to dismiss)",
                item.title
            ),
            None => self.focus_state.status_message().to_string(),
        };

        div()
            .id("poc-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .justify_between()
            .gap_3()
            .p_5()
            .bg(rgb(0x0d131a))
            .text_color(rgb(0xe8eef5))
            // Header & diagnostics
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(0x263445))
                    .bg(rgb(0x131b24))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0x63d2ff))
                                    .child(format!(
                                        "{} — Milestone 0 Gamescope PoC",
                                        banner()
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x9ab0c7))
                                    .child(format!("Frames rendered: {}", self.rendered_frames)),
                            ),
                    )
                    .child(div().text_xs().text_color(rgb(0xc6d5e6)).child(env_line))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x9ee8c7))
                            .child(format!("GPU: {gpu_label}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xf6d379))
                            .child(format!("Gamepads (gilrs): {gamepad_label}")),
                    ),
            )
            // Focusable Boot Target row + Action row
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .children(
                                row0_items
                                    .into_iter()
                                    .map(|(idx, item)| self.render_card(idx, &item, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .children(
                                row1_items
                                    .into_iter()
                                    .map(|(idx, item)| self.render_card(idx, &item, cx)),
                            ),
                    ),
            )
            // Live status echo, source counters, and recent event log
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(if self.focus_state.confirmed_index().is_some() {
                        rgb(0x38d39f)
                    } else {
                        rgb(0x263445)
                    })
                    .bg(rgb(0x131b24))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if self.focus_state.confirmed_index().is_some() {
                                rgb(0x7ef2c8)
                            } else {
                                rgb(0x9be2ff)
                            })
                            .child(confirmation_banner),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xd4e2f0))
                            .child(counters_line),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt_1()
                            .children(if recent_logs.is_empty() {
                                vec![
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x7f93a8))
                                        .child("No input events yet — try D-Pad, Left Stick, A/B, Arrows/WASD, Enter/Esc, or Tap/Click.")
                                        .into_any_element(),
                                ]
                            } else {
                                recent_logs
                                    .into_iter()
                                    .map(|line| {
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x9fb2c7))
                                            .child(line)
                                            .into_any_element()
                                    })
                                    .collect()
                            }),
                    ),
            )
            // Controls legend footer
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(0x8fa4ba))
                    .child(
                        "Controls: D-Pad / Left Stick / Arrows / WASD = Navigate  ·  A / Enter / Tap = Confirm  ·  B / Esc = Back  ·  Start / Q / Exit = Quit",
                    )
                    .child("Read-only PoC (zero NVRAM / ESP writes)"),
            )
    }
}
