//! # Multi-Modal Audio & Bezel LED Alert Engine (`src/audio.rs`)
//!
//! **Hardware Schematic Fact (Elecrow `ESP32 Display-1.28-V1.0.sch`):**
//! - The **ESP32-S3 1.28" Rotary Display** PCB has **NO onboard speaker and NO piezo buzzer**
//!   (only the older ESP32-C3 flat 1.28" board had a buzzer on GPIO 3; on the S3 Rotary board,
//!   GPIO 3 is `LCD_DC` and the PCB only has 5x WS2812 RGB LEDs on `GPIO 48`, Power LED on `GPIO 40`,
//!   and free expansion pin `GPIO 4` on the 12-pin connector).
//! - **CRITICAL:** `GPIO 33..37` on the `ESP32-S3R8` are the internal **Octal PSRAM** bus lines!
//!   Touching `GPIO 33..37` resets the PSRAM and causes the screen to reboot/flicker.
//!   Here we drive ONLY safe `GPIO 4` (for external buzzer if connected) + `GPIO 40` status LED.

use std::sync::mpsc::Receiver;

use anyhow::Result;
use esp_idf_hal::{
    delay::FreeRtos,
    gpio::{AnyOutputPin, Output, PinDriver},
    ledc::{config::TimerConfig, LedcDriver, LedcTimerDriver, Resolution},
    units::FromValueType,
};

use crate::portfolio::{assets, AnomalyEvent, AnomalyKind};

#[derive(Debug, Clone)]
pub enum AudioCommand {
    TickForward,
    TickBackward,
    ConfirmChime,
    BackMenuChime,
    SetMuted(bool),
    TestCrashSiren,
    TestBullArpeggio,
    TestVixSonar,
    TriggerAnomaly(AnomalyEvent),
}

pub struct AudioEngine<'d> {
    pwm: LedcDriver<'d>,
    _timer: LedcTimerDriver<'d, esp_idf_hal::ledc::TIMER0>,
    status_led: PinDriver<'d, AnyOutputPin, Output>,
    enabled: bool,
}

impl<'d> AudioEngine<'d> {
    pub fn new(
        timer0: esp_idf_hal::ledc::TIMER0,
        channel0: esp_idf_hal::ledc::CHANNEL0,
        buzzer_pin: AnyOutputPin,
        status_led_pin: AnyOutputPin,
    ) -> Result<Self> {
        let timer_cfg = TimerConfig::new()
            .frequency(1000.Hz())
            .resolution(Resolution::Bits10);
        let timer = LedcTimerDriver::new(timer0, &timer_cfg)?;
        let mut pwm = LedcDriver::new(channel0, &timer, buzzer_pin)?;
        pwm.set_duty(0)?;

        let mut status_led = PinDriver::output(status_led_pin)?;
        status_led.set_low()?;

        let enabled = env!("AUDIO_ENABLED") != "false";

        Ok(Self {
            pwm,
            _timer: timer,
            status_led,
            enabled,
        })
    }

    fn play_tone(&mut self, freq_hz: u32, duration_ms: u32, led_high: bool) {
        if led_high {
            let _ = self.status_led.set_high();
        } else {
            let _ = self.status_led.set_low();
        }

        if self.enabled && freq_hz >= 100 {
            unsafe {
                esp_idf_sys::ledc_set_freq(
                    esp_idf_sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
                    esp_idf_sys::ledc_timer_t_LEDC_TIMER_0,
                    freq_hz,
                );
            }
            let max_duty = self.pwm.get_max_duty();
            let _ = self.pwm.set_duty(max_duty / 2);
        }

        FreeRtos::delay_ms(duration_ms);
        let _ = self.pwm.set_duty(0);
        let _ = self.status_led.set_low();
    }

    pub fn play_tick_forward(&mut self) {
        if !self.enabled {
            return;
        }
        println!("@SFX|CW");
        self.play_tone(1800, 6, true);
        self.play_tone(2700, 8, false);
    }

    pub fn play_tick_backward(&mut self) {
        if !self.enabled {
            return;
        }
        println!("@SFX|CCW");
        self.play_tone(1900, 6, true);
        self.play_tone(1150, 8, false);
    }

    pub fn play_confirm_chime(&mut self) {
        if self.enabled {
            println!("@SFX|CONFIRM");
        }
        self.play_tone(1046, 35, true);
        FreeRtos::delay_ms(12);
        self.play_tone(1568, 55, true);
    }

    pub fn play_back_menu_chime(&mut self) {
        if self.enabled {
            println!("@SFX|BACK");
        }
        self.play_tone(1568, 35, true);
        FreeRtos::delay_ms(12);
        self.play_tone(1046, 55, true);
    }

    pub fn play_bullish_breakout(&mut self) {
        let notes = [(880, 70), (1108, 70), (1318, 80), (1760, 160)];
        for (freq, dur) in notes {
            self.play_tone(freq, dur, true);
            FreeRtos::delay_ms(20);
        }
    }

    pub fn play_bearish_siren(&mut self) {
        for _ in 0..4 {
            self.play_tone(1420, 100, true);
            self.play_tone(680, 120, false);
        }
    }

    pub fn play_vix_sonar(&mut self) {
        for _ in 0..4 {
            self.play_tone(2200, 50, true);
            FreeRtos::delay_ms(40);
        }
    }

    pub fn run_loop(&mut self, rx: Receiver<AudioCommand>) {
        self.play_confirm_chime();

        while let Ok(cmd) = rx.recv() {
            match cmd {
                AudioCommand::TickForward => self.play_tick_forward(),
                AudioCommand::TickBackward => self.play_tick_backward(),
                AudioCommand::ConfirmChime => self.play_confirm_chime(),
                AudioCommand::BackMenuChime => self.play_back_menu_chime(),
                AudioCommand::SetMuted(muted) => {
                    self.enabled = !muted;
                    if muted {
                        let _ = self.pwm.set_duty(0);
                    } else {
                        self.play_confirm_chime();
                    }
                }
                AudioCommand::TestCrashSiren => {
                    println!("@ANOMALY_AUDIO|CRASH SIREN TEST|FAVORITES|$0.00|-2.50%|15m");
                    self.play_bearish_siren();
                }
                AudioCommand::TestBullArpeggio => {
                    println!("@ANOMALY_AUDIO|PUMP ARPEGGIO TEST|FAVORITES|$0.00|+2.50%|15m");
                    self.play_bullish_breakout();
                }
                AudioCommand::TestVixSonar => {
                    println!("@ANOMALY_AUDIO|VIX SONAR TEST|VIX|22.50|+5.00%|15m");
                    self.play_vix_sonar();
                }
                AudioCommand::TriggerAnomaly(ev) => {
                    let spec = &assets()[ev.asset_index];
                    println!(
                        "@ANOMALY_AUDIO|{} ({})|{}|{}{:.2}|15m:{:+.2}% 1h:{:+.2}%|Z={:+.2}",
                        ev.kind.title(),
                        ev.timeframe,
                        spec.display_symbol,
                        spec.currency,
                        ev.price,
                        ev.change_15m_pct,
                        ev.change_1h_pct,
                        ev.zscore
                    );

                    match ev.kind {
                        AnomalyKind::FlashSpike => self.play_bullish_breakout(),
                        AnomalyKind::FlashCrash => self.play_bearish_siren(),
                        AnomalyKind::VolatilityBreakout | AnomalyKind::VixFearSurge => {
                            self.play_vix_sonar()
                        }
                    }
                }
            }
        }
    }
}
