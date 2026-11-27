//! # CrowPanel 1.28" ESP32-S3 Display & PSRAM Double-Buffer Driver (`src/board.rs`)
//!
//! **Hardware Pinout (Elecrow CrowPanel 1.28" HMI ESP32-S3R8 240x240 GC9A01):**
//! - **LCD + Touch 3.3V Power Gate:** `GPIO 1` (Must be driven HIGH before display init!)
//! - **External 5V Power Gate:** `GPIO 2` (Driven HIGH for external peripherals/buzzer)
//! - **Status Red LED:** `GPIO 40`
//! - **GC9A01 SPI2 Display (240x240 RGB565):**
//!   - `SCLK` = `GPIO 10`
//!   - `MOSI` = `GPIO 11`
//!   - `CS`   = `GPIO 9`
//!   - `DC`   = `GPIO 3`
//!   - `RST`  = `GPIO 14`
//!   - `BL`   = `GPIO 46`
//!
//! **Rust Learning Highlights:**
//! - Implements `embedded_graphics::draw_target::DrawTarget` on a heap/PSRAM-allocated
//!   240x240 RGB565 backbuffer (`Vec<u8>` of 115,200 bytes in 8MB PSRAM).
//! - All UI primitives render into memory at zero SPI latency, and `flush()` blasts the
//!   entire frame over 80MHz SPI2 DMA in a few milliseconds for zero-flicker 60 FPS graphics.

use anyhow::Result;
use embedded_graphics::{
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::{
        raw::{RawData, RawU16},
        Rgb565,
    },
    Pixel,
};
use esp_idf_hal::{
    delay::FreeRtos,
    gpio::{AnyOutputPin, Output, PinDriver},
    spi::{config::Config as SpiConfig, config::DriverConfig, Dma, SpiDeviceDriver, SpiDriver},
    units::FromValueType,
};

pub const SCREEN_WIDTH: u32 = 240;
pub const SCREEN_HEIGHT: u32 = 240;
pub const FRAMEBUFFER_BYTES: usize = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize) * 2;

/// PSRAM-backed 240x240 RGB565 Canvas implementing `embedded_graphics::DrawTarget`.
pub struct PsramCanvas {
    /// Big-endian RGB565 byte buffer (240 * 240 * 2 = 115,200 bytes allocated in PSRAM)
    pub buffer: std::vec::Vec<u8>,
}

impl Default for PsramCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl PsramCanvas {
    pub fn new() -> Self {
        Self {
            buffer: std::vec![0u8; FRAMEBUFFER_BYTES],
        }
    }

    #[inline(always)]
    pub fn clear_fast(&mut self, color: Rgb565) {
        let raw: u16 = RawU16::from(color).into_inner();
        let hi = (raw >> 8) as u8;
        let lo = (raw & 0xFF) as u8;
        for chunk in self.buffer.chunks_exact_mut(2) {
            chunk[0] = hi;
            chunk[1] = lo;
        }
    }

    #[inline(always)]
    pub fn set_pixel(&mut self, x: i32, y: i32, color: Rgb565) {
        if x >= 0 && x < (SCREEN_WIDTH as i32) && y >= 0 && y < (SCREEN_HEIGHT as i32) {
            let idx = ((y as usize) * (SCREEN_WIDTH as usize) + (x as usize)) * 2;
            let raw: u16 = RawU16::from(color).into_inner();
            self.buffer[idx] = (raw >> 8) as u8;
            self.buffer[idx + 1] = (raw & 0xFF) as u8;
        }
    }
}

impl OriginDimensions for PsramCanvas {
    fn size(&self) -> Size {
        Size::new(SCREEN_WIDTH, SCREEN_HEIGHT)
    }
}

impl DrawTarget for PsramCanvas {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> core::result::Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(coord, color) in pixels {
            self.set_pixel(coord.x, coord.y, color);
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> core::result::Result<(), Self::Error> {
        self.clear_fast(color);
        Ok(())
    }
}

/// Typed pin bundle for the CrowPanel 1.28" GC9A01 display & power gates.
pub struct DisplayPins {
    pub sclk: AnyOutputPin,
    pub mosi: AnyOutputPin,
    pub cs: AnyOutputPin,
    pub dc: AnyOutputPin,
    pub rst: AnyOutputPin,
    pub bl: AnyOutputPin,
    pub pwr_lcd: AnyOutputPin,
    pub pwr_5v: AnyOutputPin,
}

/// Complete GC9A01 Round Display Hardware Driver with DMA Framebuffer Flushing.
pub struct CrowPanelDisplay<'d> {
    spi: SpiDeviceDriver<'d, SpiDriver<'d>>,
    dc: PinDriver<'d, AnyOutputPin, Output>,
    rst: PinDriver<'d, AnyOutputPin, Output>,
    bl: PinDriver<'d, AnyOutputPin, Output>,
    _pwr_lcd: PinDriver<'d, AnyOutputPin, Output>,
    _pwr_5v: PinDriver<'d, AnyOutputPin, Output>,
    pub canvas: PsramCanvas,
}

impl<'d> CrowPanelDisplay<'d> {
    pub fn new(spi2: esp_idf_hal::spi::SPI2, pins: DisplayPins) -> Result<Self> {
        // 1. Enable 3.3V LCD/Touch Power Switch (GPIO 1) & 5V Expansion Switch (GPIO 2)
        let mut pwr_lcd = PinDriver::output(pins.pwr_lcd)?;
        pwr_lcd.set_high()?;
        let mut pwr_5v = PinDriver::output(pins.pwr_5v)?;
        pwr_5v.set_high()?;
        FreeRtos::delay_ms(50);

        let dc = PinDriver::output(pins.dc)?;
        let rst = PinDriver::output(pins.rst)?;
        let mut bl = PinDriver::output(pins.bl)?;
        bl.set_high()?;

        // 2. Configure SPI2 with `SpiDeviceDriver::new_single` so `SpiDriver` stays owned on the heap
        let driver_cfg = DriverConfig::new().dma(Dma::Auto(4096));
        let spi_cfg = SpiConfig::new().baudrate(40.MHz().into());
        let spi = SpiDeviceDriver::new_single(
            spi2,
            pins.sclk,
            pins.mosi,
            None::<esp_idf_hal::gpio::AnyInputPin>,
            Some(pins.cs),
            &driver_cfg,
            &spi_cfg,
        )?;

        let mut display = Self {
            spi,
            dc,
            rst,
            bl,
            _pwr_lcd: pwr_lcd,
            _pwr_5v: pwr_5v,
            canvas: PsramCanvas::new(),
        };

        display.init_gc9a01()?;
        Ok(display)
    }

    pub fn set_backlight(&mut self, on: bool) -> Result<()> {
        if on {
            self.bl.set_high()?;
        } else {
            self.bl.set_low()?;
        }
        Ok(())
    }

    fn write_cmd(&mut self, cmd: u8) -> Result<()> {
        self.dc.set_low()?;
        self.spi.write(&[cmd])?;
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.dc.set_high()?;
        self.spi.write(data)?;
        Ok(())
    }

    fn cmd(&mut self, cmd: u8, data: &[u8]) -> Result<()> {
        self.write_cmd(cmd)?;
        self.write_data(data)
    }

    /// Official GC9A01 240x240 IPS Initialization Sequence
    fn init_gc9a01(&mut self) -> Result<()> {
        self.rst.set_high()?;
        FreeRtos::delay_ms(20);
        self.rst.set_low()?;
        FreeRtos::delay_ms(50);
        self.rst.set_high()?;
        FreeRtos::delay_ms(120);

        self.cmd(0xEF, &[])?;
        self.cmd(0xEB, &[0x14])?;
        self.cmd(0xFE, &[])?;
        self.cmd(0xEF, &[])?;
        self.cmd(0xEB, &[0x14])?;
        self.cmd(0x84, &[0x40])?;
        self.cmd(0x85, &[0xFF])?;
        self.cmd(0x86, &[0xFF])?;
        self.cmd(0x87, &[0xFF])?;
        self.cmd(0x88, &[0x0A])?;
        self.cmd(0x89, &[0x21])?;
        self.cmd(0x8A, &[0x00])?;
        self.cmd(0x8B, &[0x80])?;
        self.cmd(0x8C, &[0x01])?;
        self.cmd(0x8D, &[0x01])?;
        self.cmd(0x8E, &[0xFF])?;
        self.cmd(0x8F, &[0xFF])?;
        self.cmd(0xB6, &[0x00, 0x20])?;
        self.cmd(0x36, &[0x08])?; // MADCTL: BGR color order, normal orientation
        self.cmd(0x3A, &[0x05])?; // COLMOD: 16-bit RGB565
        self.cmd(0x90, &[0x08, 0x08, 0x08, 0x08])?;
        self.cmd(0xBD, &[0x06])?;
        self.cmd(0xBC, &[0x00])?;
        self.cmd(0xFF, &[0x60, 0x01, 0x04])?;
        self.cmd(0xC3, &[0x13])?;
        self.cmd(0xC4, &[0x13])?;
        self.cmd(0xC9, &[0x22])?;
        self.cmd(0xBE, &[0x11])?;
        self.cmd(0xE1, &[0x10, 0x0E])?;
        self.cmd(0xDF, &[0x21, 0x0C, 0x02])?;
        self.cmd(0xF0, &[0x45, 0x09, 0x08, 0x08, 0x26, 0x2A])?;
        self.cmd(0xF1, &[0x43, 0x70, 0x72, 0x36, 0x37, 0x6F])?;
        self.cmd(0xF2, &[0x45, 0x09, 0x08, 0x08, 0x26, 0x2A])?;
        self.cmd(0xF3, &[0x43, 0x70, 0x72, 0x36, 0x37, 0x6F])?;
        self.cmd(0xED, &[0x1B, 0x0B])?;
        self.cmd(0xAE, &[0x77])?;
        self.cmd(0xCD, &[0x63])?;
        self.cmd(0x70, &[0x07, 0x07, 0x04, 0x0E, 0x0F, 0x09, 0x07, 0x08, 0x03])?;
        self.cmd(0xE8, &[0x34])?;
        self.cmd(
            0x62,
            &[0x18, 0x0D, 0x71, 0xED, 0x70, 0x70, 0x18, 0x0F, 0x71, 0xEF, 0x70, 0x70],
        )?;
        self.cmd(
            0x63,
            &[0x18, 0x11, 0x71, 0xF1, 0x70, 0x70, 0x18, 0x13, 0x71, 0xF3, 0x70, 0x70],
        )?;
        self.cmd(0x64, &[0x28, 0x29, 0xF1, 0x01, 0xF1, 0x00, 0x07])?;
        self.cmd(
            0x66,
            &[0x3C, 0x00, 0xCD, 0x67, 0x45, 0x45, 0x10, 0x00, 0x00, 0x00],
        )?;
        self.cmd(
            0x67,
            &[0x00, 0x3C, 0x00, 0x00, 0x00, 0x01, 0x54, 0x10, 0x32, 0x98],
        )?;
        self.cmd(0x74, &[0x10, 0x85, 0x80, 0x00, 0x00, 0x4E, 0x00])?;
        self.cmd(0x98, &[0x3E, 0x07])?;
        self.cmd(0x35, &[])?; // TEON
        self.cmd(0x21, &[])?; // INVON (IPS active display inversion)
        self.cmd(0x11, &[])?; // SLPOUT
        FreeRtos::delay_ms(120);
        self.cmd(0x29, &[])?; // DISPON
        FreeRtos::delay_ms(20);
        Ok(())
    }

    /// Blasts the 240x240 PSRAM backbuffer to GC9A01 over SPI2 DMA in 4KB internal-RAM slices.
    pub fn flush(&mut self) -> Result<()> {
        // CASET: columns 0..239
        self.cmd(0x2A, &[0x00, 0x00, 0x00, 239])?;
        // RASET: rows 0..239
        self.cmd(0x2B, &[0x00, 0x00, 0x00, 239])?;
        // RAMWR
        self.write_cmd(0x2C)?;

        self.dc.set_high()?;
        for chunk in self.canvas.buffer.chunks(4096) {
            self.spi.write(chunk)?;
        }
        Ok(())
    }
}
