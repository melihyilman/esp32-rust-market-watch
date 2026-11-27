//! # CrowPanel 1.28" ESP32-S3 — Rust + FreeRTOS Real-Time Stock & Anomaly Watch OS (`src/main.rs`)
//!
//! - Uses `ui::hit_test_main_menu`, `ui::hit_test_dashboard`, and `ui::hit_test_sound_lab` so
//!   touch hit-testing shares the exact pixel geometry constants with the UI renderer.
//! - Copies a lightweight `UiSnapshot` under the mutex and renders completely lock-free.

pub mod anomaly;
pub mod audio;
pub mod board;
pub mod input;
pub mod network;
pub mod portfolio;
pub mod ui;

use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use anyhow::Result;
use esp_idf_hal::{
    cpu::Core,
    delay::FreeRtos,
    gpio::{AnyIOPin, AnyOutputPin},
    peripherals::Peripherals,
    task::thread::ThreadSpawnConfiguration,
};
use esp_idf_svc::{
    eventloop::EspSystemEventLoop, log::EspLogger, nvs::EspDefaultNvsPartition,
};

use crate::{
    audio::{AudioCommand, AudioEngine},
    board::{CrowPanelDisplay, DisplayPins},
    input::{InputController, InputEvent, InputPins},
    portfolio::{
        assets, dashboard_indices, AnomalyEvent, AnomalyKind, AnomalyTimeframe, MenuTab,
        SharedPortfolioState, SoundMenuAction, WatchScreen, WhatsAppState,
    },
    ui::{
        hit_test_dashboard, hit_test_main_menu, hit_test_sound_lab, UiRenderer, UiSnapshot,
    },
};

fn main() -> Result<()> {
    esp_idf_sys::link_patches();
    EspLogger::initialize_default();

    log::info!("==========================================================");
    log::info!(" CrowPanel 1.28\" ESP32-S3 — Chrono-Financial Anomaly OS");
    log::info!(" Coordinate Touch Hit-Testing + Rotary Knob + Hold-to-Back");
    log::info!("==========================================================");

    let peripherals = Peripherals::take()?;
    let sysloop = EspSystemEventLoop::take()?;
    let nvs = EspDefaultNvsPartition::take()?;
    let pins = peripherals.pins;

    let shared_state = Arc::new(Mutex::new(SharedPortfolioState::new()));

    let (input_tx, input_rx) = mpsc::sync_channel::<InputEvent>(32);
    let (audio_tx, audio_rx) = mpsc::sync_channel::<AudioCommand>(24);

    let mut display = CrowPanelDisplay::new(
        peripherals.spi2,
        DisplayPins {
            sclk: AnyOutputPin::from(pins.gpio10),
            mosi: AnyOutputPin::from(pins.gpio11),
            cs: AnyOutputPin::from(pins.gpio9),
            dc: AnyOutputPin::from(pins.gpio3),
            rst: AnyOutputPin::from(pins.gpio14),
            bl: AnyOutputPin::from(pins.gpio46),
            pwr_lcd: AnyOutputPin::from(pins.gpio1),
            pwr_5v: AnyOutputPin::from(pins.gpio2),
        },
    )?;

    let mut renderer = UiRenderer::new();
    if let Ok(st) = shared_state.lock() {
        let snap = UiSnapshot::capture(&st);
        drop(st);
        renderer.render_snapshot(&mut display.canvas, &snap);
    }
    display.flush()?;

    // Spawn Audio & Bezel LED Task on Core 1
    let mut audio_engine = AudioEngine::new(
        peripherals.ledc.timer0,
        peripherals.ledc.channel0,
        AnyOutputPin::from(pins.gpio4),
        AnyOutputPin::from(pins.gpio40),
    )?;

    ThreadSpawnConfiguration {
        name: Some(b"audio_siren\0"),
        stack_size: 8192,
        priority: 12,
        pin_to_core: Some(Core::Core1),
        ..Default::default()
    }
    .set()?;

    thread::Builder::new()
        .stack_size(8192)
        .spawn(move || {
            audio_engine.run_loop(audio_rx);
        })?;

    // Spawn Rotary Encoder + Coordinate-Accurate Touch Task on Core 1
    let mut input_ctrl = InputController::new(
        peripherals.i2c1,
        InputPins {
            enc_a: AnyIOPin::from(pins.gpio45),
            enc_b: AnyIOPin::from(pins.gpio42),
            btn_knob: AnyIOPin::from(pins.gpio41),
            btn_boot: AnyIOPin::from(pins.gpio0),
            touch_sda: AnyIOPin::from(pins.gpio6),
            touch_scl: AnyIOPin::from(pins.gpio7),
            touch_rst: AnyOutputPin::from(pins.gpio13),
        },
    )?;

    ThreadSpawnConfiguration {
        name: Some(b"input_poller\0"),
        stack_size: 8192,
        priority: 14,
        pin_to_core: Some(Core::Core1),
        ..Default::default()
    }
    .set()?;

    thread::Builder::new()
        .stack_size(8192)
        .spawn(move || {
            input_ctrl.run_poll_loop(input_tx);
        })?;

    // Spawn Network, Wi-Fi, Live Market Fetcher & 15m/1h Anomaly DSP Task on Core 0
    let net_state = Arc::clone(&shared_state);
    let net_audio_tx = audio_tx.clone();
    let modem = peripherals.modem;

    ThreadSpawnConfiguration {
        name: Some(b"net_market_dsp\0"),
        stack_size: 24576,
        priority: 8,
        pin_to_core: Some(Core::Core0),
        ..Default::default()
    }
    .set()?;

    thread::Builder::new()
        .stack_size(24576)
        .spawn(move || {
            network::run_network_and_market_worker(modem, sysloop, nvs, net_state, net_audio_tx);
        })?;

    ThreadSpawnConfiguration::default().set()?;

    loop {
        while let Ok(evt) = input_rx.try_recv() {
            if let Ok(mut st) = shared_state.lock() {
                if matches!(evt, InputEvent::ButtonClick | InputEvent::TouchTap { .. }) {
                    if let Some(ref mut anom) = st.active_anomaly {
                        if !anom.acknowledged {
                            anom.acknowledged = true;
                        }
                    }
                }

                if evt == InputEvent::HoldBackToMenu && st.active_screen != WatchScreen::MainMenu {
                    st.active_screen = WatchScreen::MainMenu;
                    if !st.audio_muted {
                        let _ = audio_tx.try_send(AudioCommand::BackMenuChime);
                    }
                    continue;
                }

                match st.active_screen {
                    WatchScreen::MainMenu => match evt {
                        InputEvent::RotateForward | InputEvent::SwipeUp => {
                            st.step_menu(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::RotateBackward | InputEvent::SwipeDown => {
                            st.step_menu(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::ButtonClick => {
                            let idx = st.menu_index;
                            enter_menu_tab(&mut st, idx, &audio_tx);
                        }
                        InputEvent::TouchTap { x: _, y } => {
                            if let Some(idx) = hit_test_main_menu(y) {
                                st.menu_index = idx;
                                enter_menu_tab(&mut st, idx, &audio_tx);
                            }
                        }
                        InputEvent::HoldBackToMenu => {}
                    },

                    WatchScreen::Dashboard => match evt {
                        InputEvent::RotateForward | InputEvent::SwipeUp => {
                            st.step_dashboard(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::RotateBackward | InputEvent::SwipeDown => {
                            st.step_dashboard(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::ButtonClick => {
                            let dash = dashboard_indices();
                            if !dash.is_empty() {
                                let slot = st.dashboard_cursor % dash.len();
                                st.selected_asset = dash[slot];
                                st.active_screen = WatchScreen::AllAssets;
                                if !st.audio_muted {
                                    let _ = audio_tx.try_send(AudioCommand::ConfirmChime);
                                }
                            }
                        }
                        InputEvent::TouchTap { x: _, y } => {
                            let dash = dashboard_indices();
                            if let Some(slot) = hit_test_dashboard(y) {
                                if slot < dash.len() {
                                    st.dashboard_cursor = slot;
                                    st.selected_asset = dash[slot];
                                    st.active_screen = WatchScreen::AllAssets;
                                    if !st.audio_muted {
                                        let _ = audio_tx.try_send(AudioCommand::ConfirmChime);
                                    }
                                }
                            }
                        }
                        InputEvent::HoldBackToMenu => {}
                    },

                    WatchScreen::Favorites => match evt {
                        InputEvent::RotateForward | InputEvent::SwipeUp => {
                            st.step_favorite(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::RotateBackward | InputEvent::SwipeDown => {
                            st.step_favorite(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::TouchTap { x, y: _ } => {
                            if x < 95 {
                                st.step_favorite(-1);
                                if !st.audio_muted {
                                    let _ = audio_tx.try_send(AudioCommand::TickBackward);
                                }
                            } else if x > 145 {
                                st.step_favorite(1);
                                if !st.audio_muted {
                                    let _ = audio_tx.try_send(AudioCommand::TickForward);
                                }
                            }
                        }
                        InputEvent::ButtonClick | InputEvent::HoldBackToMenu => {}
                    },

                    WatchScreen::AllAssets => match evt {
                        InputEvent::RotateForward => {
                            st.step_asset(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::RotateBackward => {
                            st.step_asset(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::SwipeUp => {
                            st.step_group(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::SwipeDown => {
                            st.step_group(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::TouchTap { x, y: _ } => {
                            if x < 95 {
                                st.step_asset(-1);
                                if !st.audio_muted {
                                    let _ = audio_tx.try_send(AudioCommand::TickBackward);
                                }
                            } else if x > 145 {
                                st.step_asset(1);
                                if !st.audio_muted {
                                    let _ = audio_tx.try_send(AudioCommand::TickForward);
                                }
                            }
                        }
                        InputEvent::ButtonClick | InputEvent::HoldBackToMenu => {}
                    },

                    WatchScreen::SoundLab => match evt {
                        InputEvent::RotateForward | InputEvent::SwipeUp => {
                            st.step_sound_menu(1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickForward);
                            }
                        }
                        InputEvent::RotateBackward | InputEvent::SwipeDown => {
                            st.step_sound_menu(-1);
                            if !st.audio_muted {
                                let _ = audio_tx.try_send(AudioCommand::TickBackward);
                            }
                        }
                        InputEvent::ButtonClick => {
                            let idx = st.sound_menu_index;
                            execute_sound_lab_action(&mut st, idx, &audio_tx);
                        }
                        InputEvent::TouchTap { x: _, y } => {
                            if let Some(row) = hit_test_sound_lab(y) {
                                st.sound_menu_index = row;
                                execute_sound_lab_action(&mut st, row, &audio_tx);
                            }
                        }
                        InputEvent::HoldBackToMenu => {}
                    },
                }
            }
        }

        // Capture a Copy snapshot under a microsecond lock, then render lock-free
        let maybe_snap = shared_state.lock().ok().map(|st| UiSnapshot::capture(&st));
        if let Some(snap) = maybe_snap {
            renderer.render_snapshot(&mut display.canvas, &snap);
        }

        let _ = display.flush();
        FreeRtos::delay_ms(28);
    }
}

fn enter_menu_tab(
    st: &mut SharedPortfolioState,
    menu_idx: usize,
    audio_tx: &mpsc::SyncSender<AudioCommand>,
) {
    if !st.audio_muted {
        let _ = audio_tx.try_send(AudioCommand::ConfirmChime);
    }
    match MenuTab::ALL[menu_idx % MenuTab::ALL.len()] {
        MenuTab::Dashboard => {
            st.active_screen = WatchScreen::Dashboard;
        }
        MenuTab::AllAssets => {
            st.active_screen = WatchScreen::AllAssets;
        }
        MenuTab::Favorites => {
            st.selected_asset = st.current_favorite_asset_index();
            st.active_screen = WatchScreen::Favorites;
        }
        MenuTab::SoundAndAlarms => {
            st.active_screen = WatchScreen::SoundLab;
        }
    }
}

fn execute_sound_lab_action(
    st: &mut SharedPortfolioState,
    action_idx: usize,
    audio_tx: &mpsc::SyncSender<AudioCommand>,
) {
    match SoundMenuAction::ALL[action_idx % SoundMenuAction::ALL.len()] {
        SoundMenuAction::SendWhatsAppTestAlert => {
            st.whatsapp_test_requested = true;
            st.whatsapp_state = WhatsAppState::Queued;
            let _ = audio_tx.try_send(AudioCommand::ConfirmChime);
        }
        SoundMenuAction::PlayCrashSiren => {
            let _ = audio_tx.try_send(AudioCommand::TestCrashSiren);
        }
        SoundMenuAction::PlayBullArpeggio => {
            let _ = audio_tx.try_send(AudioCommand::TestBullArpeggio);
        }
        SoundMenuAction::PlayVixSonar => {
            let _ = audio_tx.try_send(AudioCommand::TestVixSonar);
        }
        SoundMenuAction::SimulateFavoriteCrash => {
            let fav_idx = st.current_favorite_asset_index();
            let q = st.quotes[fav_idx];
            let demo_ev = AnomalyEvent {
                asset_index: fav_idx,
                kind: AnomalyKind::FlashCrash,
                timeframe: AnomalyTimeframe::Test15m,
                price: q.price,
                change_15m_pct: q.change_15m_pct,
                change_1h_pct: q.change_1h_pct,
                change_24h_pct: q.change_pct,
                zscore: q.rolling_zscore,
                timestamp_epoch: q.last_update_epoch,
                acknowledged: false,
            };
            log::warn!(
                "Triggering Favorite Alert Test on {} (live={})",
                assets()[fav_idx].display_symbol,
                q.live
            );
            st.active_anomaly = Some(demo_ev);
            st.whatsapp_test_requested = true;
            let _ = audio_tx.try_send(AudioCommand::TriggerAnomaly(demo_ev));
        }
        SoundMenuAction::ToggleMute => {
            st.audio_muted = !st.audio_muted;
            let _ = audio_tx.try_send(AudioCommand::SetMuted(st.audio_muted));
        }
        SoundMenuAction::BackToMainMenu => {
            st.active_screen = WatchScreen::MainMenu;
            if !st.audio_muted {
                let _ = audio_tx.try_send(AudioCommand::BackMenuChime);
            }
        }
    }
}
