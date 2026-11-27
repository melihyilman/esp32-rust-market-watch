//! # Precision Rotary Encoder, Push Switch & Coordinate-Accurate CST816D Touch Driver (`src/input.rs`)
//!
//! - Polls the `EC3501-C15H30P3` quadrature rotary encoder at **1000 Hz (`1 ms`)**.
//! - Requires a **full 4-transition quadrature cycle** (or 3 transitions returning to physical rest groove `0b11`)
//!   with a **45 ms** anti-bounce guard so 1 physical click always equals 1 clean step.
//! - Polls `GPIO 41` mechanical click button and `CST816D` I2C capacitive touch every 16th tick (`16 ms`).

use std::sync::mpsc::SyncSender;

use anyhow::Result;
use esp_idf_hal::{
    gpio::{AnyIOPin, AnyOutputPin, Input, PinDriver, Pull},
    i2c::{I2cConfig, I2cDriver},
    units::FromValueType,
};

const CST816D_I2C_ADDR: u8 = 0x15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    RotateForward,
    RotateBackward,
    SwipeUp,
    SwipeDown,
    ButtonClick,
    TouchTap { x: i16, y: i16 },
    HoldBackToMenu,
}

/// Typed pin bundle for rotary encoder, mechanical switch, and CST816D capacitive touch.
pub struct InputPins {
    pub enc_a: AnyIOPin,
    pub enc_b: AnyIOPin,
    pub btn_knob: AnyIOPin,
    pub btn_boot: AnyIOPin,
    pub touch_sda: AnyIOPin,
    pub touch_scl: AnyIOPin,
    pub touch_rst: AnyOutputPin,
}

pub struct InputController<'d> {
    enc_a: PinDriver<'d, AnyIOPin, Input>,
    enc_b: PinDriver<'d, AnyIOPin, Input>,
    btn_knob: PinDriver<'d, AnyIOPin, Input>,
    btn_boot: PinDriver<'d, AnyIOPin, Input>,
    i2c: Option<I2cDriver<'d>>,
    last_ab: u8,
    enc_accum: i8,
    enc_cooldown_ticks: u32,
    btn_pressed_ticks: u32,
    btn_long_fired: bool,
    post_long_cooldown_ticks: u32,
    touch_hold_ticks: u32,
    touch_start_x: i16,
    touch_start_y: i16,
    touch_last_x: i16,
    touch_last_y: i16,
}

impl<'d> InputController<'d> {
    pub fn new(i2c1: esp_idf_hal::i2c::I2C1, pins: InputPins) -> Result<Self> {
        let mut touch_rst_pin = PinDriver::output(pins.touch_rst)?;
        let _ = touch_rst_pin.set_low();
        esp_idf_hal::delay::FreeRtos::delay_ms(10);
        let _ = touch_rst_pin.set_high();
        esp_idf_hal::delay::FreeRtos::delay_ms(30);

        let mut enc_a = PinDriver::input(pins.enc_a)?;
        let _ = enc_a.set_pull(Pull::Up);
        let mut enc_b = PinDriver::input(pins.enc_b)?;
        let _ = enc_b.set_pull(Pull::Up);

        let mut btn_knob = PinDriver::input(pins.btn_knob)?;
        let _ = btn_knob.set_pull(Pull::Up);
        let mut btn_boot = PinDriver::input(pins.btn_boot)?;
        let _ = btn_boot.set_pull(Pull::Up);

        let i2c_cfg = I2cConfig::new().baudrate(400.kHz().into());
        let i2c = I2cDriver::new(i2c1, pins.touch_sda, pins.touch_scl, &i2c_cfg).ok();

        let a = u8::from(enc_a.is_high());
        let b = u8::from(enc_b.is_high());

        Ok(Self {
            enc_a,
            enc_b,
            btn_knob,
            btn_boot,
            i2c,
            last_ab: (a << 1) | b,
            enc_accum: 0,
            enc_cooldown_ticks: 0,
            btn_pressed_ticks: 0,
            btn_long_fired: false,
            post_long_cooldown_ticks: 0,
            touch_hold_ticks: 0,
            touch_start_x: 0,
            touch_start_y: 0,
            touch_last_x: 0,
            touch_last_y: 0,
        })
    }

    pub fn run_poll_loop(&mut self, tx: SyncSender<InputEvent>) {
        let mut loop_counter: u32 = 0;

        const QDEC_TABLE: [i8; 16] = [0, -1, 1, 0, 1, 0, 0, -1, -1, 0, 0, 1, 0, 1, -1, 0];

        loop {
            if self.enc_cooldown_ticks > 0 {
                self.enc_cooldown_ticks -= 1;
            }

            let a = u8::from(self.enc_a.is_high());
            let b = u8::from(self.enc_b.is_high());
            let cur_ab = (a << 1) | b;
            if cur_ab != self.last_ab {
                let idx = ((self.last_ab << 2) | cur_ab) as usize & 0x0F;
                let step = QDEC_TABLE[idx];
                self.last_ab = cur_ab;

                if step != 0 {
                    self.enc_accum += step;

                    if (self.enc_accum >= 4 || (cur_ab == 0b11 && self.enc_accum >= 3))
                        && self.enc_cooldown_ticks == 0
                    {
                        self.enc_accum = 0;
                        self.enc_cooldown_ticks = 45;
                        let _ = tx.try_send(InputEvent::RotateForward);
                    } else if (self.enc_accum <= -4 || (cur_ab == 0b11 && self.enc_accum <= -3))
                        && self.enc_cooldown_ticks == 0
                    {
                        self.enc_accum = 0;
                        self.enc_cooldown_ticks = 45;
                        let _ = tx.try_send(InputEvent::RotateBackward);
                    } else if cur_ab == 0b11 {
                        self.enc_accum = 0;
                    }
                }
            }

            if (loop_counter & 15) == 0 {
                if self.post_long_cooldown_ticks > 0 {
                    self.post_long_cooldown_ticks -= 1;
                }

                let pressed = self.btn_knob.is_low() || self.btn_boot.is_low();
                if pressed {
                    self.btn_pressed_ticks = self.btn_pressed_ticks.saturating_add(1);
                    if self.btn_pressed_ticks == 45 && !self.btn_long_fired {
                        self.btn_long_fired = true;
                        self.post_long_cooldown_ticks = 40;
                        let _ = tx.try_send(InputEvent::HoldBackToMenu);
                    }
                } else {
                    if self.btn_pressed_ticks > 0 {
                        if self.btn_pressed_ticks >= 3
                            && !self.btn_long_fired
                            && self.post_long_cooldown_ticks == 0
                        {
                            let _ = tx.try_send(InputEvent::ButtonClick);
                        }
                        if self.btn_long_fired {
                            self.post_long_cooldown_ticks = 25;
                        }
                    }
                    self.btn_pressed_ticks = 0;
                    self.btn_long_fired = false;
                }

                self.poll_cst816d(&tx);
            }

            loop_counter = loop_counter.wrapping_add(1);
            esp_idf_hal::delay::FreeRtos::delay_ms(1);
        }
    }

    fn poll_cst816d(&mut self, tx: &SyncSender<InputEvent>) {
        let Some(ref mut i2c) = self.i2c else {
            return;
        };

        let mut buf = [0u8; 6];
        if i2c
            .write_read(CST816D_I2C_ADDR, &[0x01], &mut buf, 10)
            .is_err()
        {
            return;
        }

        let fingers = buf[1] & 0x0F;
        let x = (((buf[2] & 0x0F) as i16) << 8) | (buf[3] as i16);
        let y = (((buf[4] & 0x0F) as i16) << 8) | (buf[5] as i16);

        let valid_coord = (5..=235).contains(&x) && (5..=235).contains(&y);

        if fingers == 1 && valid_coord {
            if self.touch_hold_ticks == 0 {
                self.touch_start_x = x;
                self.touch_start_y = y;
            }
            self.touch_hold_ticks = self.touch_hold_ticks.saturating_add(1);
            self.touch_last_x = x;
            self.touch_last_y = y;
        } else if self.touch_hold_ticks > 0 {
            let held = self.touch_hold_ticks;
            self.touch_hold_ticks = 0;

            if !(2..70).contains(&held) || self.post_long_cooldown_ticks > 0 {
                return;
            }

            let dx = self.touch_last_x - self.touch_start_x;
            let dy = self.touch_last_y - self.touch_start_y;

            if dx.abs() > 30 && dx.abs() > dy.abs() {
                if dx < 0 {
                    let _ = tx.try_send(InputEvent::RotateForward);
                } else {
                    let _ = tx.try_send(InputEvent::RotateBackward);
                }
            } else if dy.abs() > 30 && dy.abs() > dx.abs() {
                if dy < 0 {
                    let _ = tx.try_send(InputEvent::SwipeUp);
                } else {
                    let _ = tx.try_send(InputEvent::SwipeDown);
                }
            } else if dx.abs() <= 18 && dy.abs() <= 18 {
                let _ = tx.try_send(InputEvent::TouchTap {
                    x: self.touch_last_x,
                    y: self.touch_last_y,
                });
            }
        }
    }
}
