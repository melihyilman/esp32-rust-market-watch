//! # High-Legibility Chrono-Financial Watch OS UI Engine (`src/ui.rs`)
//!
//! - **Shared Hit-Testing Constants**: Layout constants (`MAIN_MENU_Y_START`, `DASH_Y_START`, `SOUND_Y_START`)
//!   are shared directly with touch hit-testing functions (`hit_test_main_menu`, `hit_test_dashboard`, `hit_test_sound_lab`)
//!   so touch coordinates never drift from rendered pixels.
//! - **Snapshot Rendering**: Renders from a lightweight `UiSnapshot` value copied in microseconds under the mutex,
//!   so software rasterization never blocks the network or input threads.
//! - **Strict Daily (`24S`) Green/Red Color Authority** + **Large Bold Fonts Only**.

use core::f32::consts::PI;
use core::fmt::Write;

use embedded_graphics::{
    mono_font::{
        ascii::{FONT_10X20, FONT_6X13_BOLD, FONT_7X13_BOLD, FONT_9X15_BOLD},
        MonoTextStyle,
    },
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{
        Circle, Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, RoundedRectangle,
    },
    text::{Alignment, Text},
};

use crate::{
    board::PsramCanvas,
    network::StackBuf,
    portfolio::{
        assets, dashboard_indices, favorite_indices, total_assets, AnomalyEvent, AssetQuote,
        Currency, MenuTab, SharedPortfolioState, SoundMenuAction, WatchScreen, WhatsAppState,
        WifiStatus,
    },
};

// ==================== HIGH-CONTRAST WATCH PALETTE (RGB565) ====================
pub const COL_BG_BLACK: Rgb565 = Rgb565::new(0, 0, 0);
pub const COL_BG_CARD: Rgb565 = Rgb565::new(2, 5, 10);
pub const COL_BG_CARD_SEL: Rgb565 = Rgb565::new(4, 10, 18);
pub const COL_RING_TRACK: Rgb565 = Rgb565::new(5, 11, 16);
pub const COL_BULL_BRIGHT: Rgb565 = Rgb565::new(0, 63, 18);
pub const COL_BULL_BG: Rgb565 = Rgb565::new(0, 16, 4);
pub const COL_BEAR_BRIGHT: Rgb565 = Rgb565::new(31, 10, 10);
pub const COL_BEAR_BG: Rgb565 = Rgb565::new(12, 2, 3);
pub const COL_CYAN_BRIGHT: Rgb565 = Rgb565::new(0, 58, 31);
pub const COL_GOLD_BRIGHT: Rgb565 = Rgb565::new(31, 50, 0);
pub const COL_TEXT_WHITE: Rgb565 = Rgb565::WHITE;

// ==================== SHARED LAYOUT & TOUCH GEOMETRY ====================
const MAIN_MENU_Y_START: i32 = 48;
const MAIN_MENU_STRIDE: i32 = 35;
const MAIN_MENU_HEIGHT: i32 = 31;

const DASH_Y_START: i32 = 43;
const DASH_STRIDE: i32 = 51;
const DASH_HEIGHT: i32 = 46;

const SOUND_TEXT_Y_START: i32 = 62;
const SOUND_STRIDE: i32 = 21;
const SOUND_BOX_OFFSET_TOP: i32 = 13;
const SOUND_BOX_HEIGHT: i32 = 19;

/// Exact touch hit-test for the 4 Main Menu cards using rendered pixel coordinates.
#[inline]
pub fn hit_test_main_menu(y: i16) -> Option<usize> {
    let yi = y as i32;
    for i in 0..MenuTab::ALL.len() {
        let top = MAIN_MENU_Y_START + (i as i32) * MAIN_MENU_STRIDE - 2;
        let bot = top + MAIN_MENU_HEIGHT + 4;
        if (top..=bot).contains(&yi) {
            return Some(i);
        }
    }
    None
}

/// Exact touch hit-test for the 3 Dashboard cards using rendered pixel coordinates.
#[inline]
pub fn hit_test_dashboard(y: i16) -> Option<usize> {
    let yi = y as i32;
    let count = dashboard_indices().len().min(3);
    for slot in 0..count {
        let top = DASH_Y_START + (slot as i32) * DASH_STRIDE - 2;
        let bot = top + DASH_HEIGHT + 4;
        if (top..=bot).contains(&yi) {
            return Some(slot);
        }
    }
    None
}

/// Exact touch hit-test for the 7 Sound & Alarm rows using rendered pixel coordinates.
#[inline]
pub fn hit_test_sound_lab(y: i16) -> Option<usize> {
    let yi = y as i32;
    for i in 0..SoundMenuAction::ALL.len() {
        let text_y = SOUND_TEXT_Y_START + (i as i32) * SOUND_STRIDE;
        let top = text_y - SOUND_BOX_OFFSET_TOP - 1;
        let bot = top + SOUND_BOX_HEIGHT + 2;
        if (top..=bot).contains(&yi) {
            return Some(i);
        }
    }
    None
}

/// Lightweight `Copy` snapshot of the visible UI state so the mutex is released before rendering.
#[derive(Clone, Copy)]
pub struct UiSnapshot {
    pub wifi: WifiStatus,
    pub active_screen: WatchScreen,
    pub menu_index: usize,
    pub sound_menu_index: usize,
    pub selected_asset: usize,
    pub favorite_cursor: usize,
    pub dashboard_cursor: usize,
    pub synced_count: usize,
    pub active_anomaly: Option<AnomalyEvent>,
    pub whatsapp_state: WhatsAppState,
    pub active_quote: AssetQuote,
    pub dash_quotes: [(usize, AssetQuote); 3],
    pub dash_len: usize,
}

impl UiSnapshot {
    pub fn capture(st: &SharedPortfolioState) -> Self {
        let total = total_assets();
        let asset_idx = match st.active_screen {
            WatchScreen::Favorites => st.current_favorite_asset_index(),
            _ => st.selected_asset.min(total.saturating_sub(1)),
        };
        let active_quote = st.quotes.get(asset_idx).copied().unwrap_or_default();

        let dash = dashboard_indices();
        let dash_len = dash.len().min(3);
        let mut dash_quotes = [(0usize, AssetQuote::default()); 3];
        for (i, &d_idx) in dash.iter().take(3).enumerate() {
            dash_quotes[i] = (d_idx, st.quotes.get(d_idx).copied().unwrap_or_default());
        }

        Self {
            wifi: st.wifi,
            active_screen: st.active_screen,
            menu_index: st.menu_index,
            sound_menu_index: st.sound_menu_index,
            selected_asset: asset_idx,
            favorite_cursor: st.favorite_cursor,
            dashboard_cursor: st.dashboard_cursor,
            synced_count: st.synced_count,
            active_anomaly: st.active_anomaly,
            whatsapp_state: st.whatsapp_state,
            active_quote,
            dash_quotes,
            dash_len,
        }
    }
}

pub struct UiRenderer {
    pub frame_tick: u32,
}

impl Default for UiRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl UiRenderer {
    pub const fn new() -> Self {
        Self { frame_tick: 0 }
    }

    pub fn render_snapshot(&mut self, canvas: &mut PsramCanvas, snap: &UiSnapshot) {
        self.frame_tick = self.frame_tick.wrapping_add(1);

        match snap.active_screen {
            WatchScreen::MainMenu => self.render_main_menu(canvas, snap),
            WatchScreen::Dashboard => self.render_dashboard_trio(canvas, snap),
            WatchScreen::AllAssets => self.render_asset_card(canvas, snap, false),
            WatchScreen::Favorites => self.render_asset_card(canvas, snap, true),
            WatchScreen::SoundLab => self.render_sound_lab(canvas, snap),
        }

        if let Some(ref anomaly) = snap.active_anomaly {
            if !anomaly.acknowledged {
                self.render_top_anomaly_toast(canvas, anomaly);
            }
        }
    }

    // =========================================================================
    // 0. MAIN CIRCULAR LAUNCHER MENU
    // =========================================================================
    fn render_main_menu(&self, canvas: &mut PsramCanvas, snap: &UiSnapshot) {
        canvas.clear_fast(COL_BG_BLACK);

        draw_full_ring(canvas, 115, 4, COL_RING_TRACK);
        let seg_start = (snap.menu_index as f32) * 90.0 - 45.0;
        draw_polar_arc(
            canvas,
            115,
            6,
            seg_start,
            seg_start + 84.0,
            COL_CYAN_BRIGHT,
        );

        let mut hdr = StackBuf::<32>::new();
        let hdr_col = match snap.wifi {
            WifiStatus::Connected { .. } => {
                let _ = write!(hdr, "ONLINE  {}/{}", snap.synced_count, total_assets());
                COL_BULL_BRIGHT
            }
            WifiStatus::Connecting { attempt } => {
                let _ = write!(hdr, "WIFI BAGLANIYOR #{attempt}");
                COL_GOLD_BRIGHT
            }
            WifiStatus::Error(err) => {
                let _ = hdr.write_str(err.label());
                COL_BEAR_BRIGHT
            }
            WifiStatus::Booting => {
                let _ = hdr.write_str("WIFI BASLATILIYOR...");
                COL_GOLD_BRIGHT
            }
        };

        let _ = Text::with_alignment(
            hdr.as_str(),
            Point::new(120, 38),
            MonoTextStyle::new(&FONT_7X13_BOLD, hdr_col),
            Alignment::Center,
        )
        .draw(canvas);

        for (i, tab) in MenuTab::ALL.iter().enumerate() {
            let is_sel = i == snap.menu_index;
            let y_top = MAIN_MENU_Y_START + (i as i32) * MAIN_MENU_STRIDE;

            let rect = RoundedRectangle::with_equal_corners(
                Rectangle::new(
                    Point::new(24, y_top),
                    Size::new(192, MAIN_MENU_HEIGHT as u32),
                ),
                Size::new(10, 10),
            );

            let (fill, stroke, width, text_col) = if is_sel {
                (COL_BG_CARD_SEL, COL_CYAN_BRIGHT, 2, COL_GOLD_BRIGHT)
            } else {
                (COL_BG_CARD, COL_RING_TRACK, 1, COL_TEXT_WHITE)
            };

            let _ = rect
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(fill)
                        .stroke_color(stroke)
                        .stroke_width(width)
                        .build(),
                )
                .draw(canvas);

            let _ = Text::with_alignment(
                tab.title(),
                Point::new(120, y_top + 20),
                MonoTextStyle::new(&FONT_9X15_BOLD, text_col),
                Alignment::Center,
            )
            .draw(canvas);
        }
    }

    // =========================================================================
    // 1. DASHBOARD VIEW (Colored Strictly by DAILY 24h!)
    // =========================================================================
    fn render_dashboard_trio(&self, canvas: &mut PsramCanvas, snap: &UiSnapshot) {
        canvas.clear_fast(COL_BG_BLACK);
        draw_full_ring(canvas, 115, 4, COL_RING_TRACK);

        let _ = Text::with_alignment(
            "DASHBOARD (24S)",
            Point::new(120, 34),
            MonoTextStyle::new(&FONT_7X13_BOLD, COL_GOLD_BRIGHT),
            Alignment::Center,
        )
        .draw(canvas);

        let all_specs = assets();
        for (slot, &(asset_idx, ref q)) in snap.dash_quotes.iter().take(snap.dash_len).enumerate() {
            let spec = &all_specs[asset_idx];
            let is_focused = slot == (snap.dashboard_cursor % snap.dash_len.max(1));
            let y_box = DASH_Y_START + (slot as i32) * DASH_STRIDE;

            let is_daily_bull = q.change_pct >= 0.0;
            let (daily_col, card_bg) = if !q.live {
                (COL_CYAN_BRIGHT, COL_BG_CARD)
            } else if is_daily_bull {
                (COL_BULL_BRIGHT, COL_BULL_BG)
            } else {
                (COL_BEAR_BRIGHT, COL_BEAR_BG)
            };

            let card = RoundedRectangle::with_equal_corners(
                Rectangle::new(Point::new(20, y_box), Size::new(200, DASH_HEIGHT as u32)),
                Size::new(9, 9),
            );
            let _ = card
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(card_bg)
                        .stroke_color(if is_focused { COL_TEXT_WHITE } else { daily_col })
                        .stroke_width(if is_focused { 2 } else { 1 })
                        .build(),
                )
                .draw(canvas);

            let _ = Text::with_alignment(
                spec.display_symbol,
                Point::new(28, y_box + 18),
                MonoTextStyle::new(&FONT_9X15_BOLD, COL_TEXT_WHITE),
                Alignment::Left,
            )
            .draw(canvas);

            let mut p_buf = StackBuf::<24>::new();
            if q.live {
                write_price(
                    &mut p_buf,
                    spec.currency,
                    q.price,
                    spec.decimals_for_price(q.price),
                );
            } else {
                let _ = p_buf.write_str("...");
            }
            let _ = Text::with_alignment(
                p_buf.as_str(),
                Point::new(212, y_box + 18),
                MonoTextStyle::new(&FONT_9X15_BOLD, COL_TEXT_WHITE),
                Alignment::Right,
            )
            .draw(canvas);

            if q.live {
                let mut d_buf = StackBuf::<16>::new();
                let _ = write!(d_buf, "24s:{:+.2}%", q.change_pct);
                let _ = Text::with_alignment(
                    d_buf.as_str(),
                    Point::new(28, y_box + 38),
                    MonoTextStyle::new(&FONT_7X13_BOLD, daily_col),
                    Alignment::Left,
                )
                .draw(canvas);

                let mut m15_buf = StackBuf::<16>::new();
                let _ = write!(m15_buf, "15d:{:+.2}%", q.change_15m_pct);
                let c15_col = if q.change_15m_pct >= 0.0 {
                    COL_BULL_BRIGHT
                } else {
                    COL_BEAR_BRIGHT
                };
                let _ = Text::with_alignment(
                    m15_buf.as_str(),
                    Point::new(212, y_box + 38),
                    MonoTextStyle::new(&FONT_7X13_BOLD, c15_col),
                    Alignment::Right,
                )
                .draw(canvas);
            } else {
                let _ = Text::with_alignment(
                    "CANLI VERI CEKILIYOR",
                    Point::new(120, y_box + 38),
                    MonoTextStyle::new(&FONT_6X13_BOLD, COL_GOLD_BRIGHT),
                    Alignment::Center,
                )
                .draw(canvas);
            }
        }
    }

    // =========================================================================
    // 2 & 3. ASSET DETAIL CARD (Daily Green/Red Authority)
    // =========================================================================
    fn render_asset_card(
        &self,
        canvas: &mut PsramCanvas,
        snap: &UiSnapshot,
        favorites_mode: bool,
    ) {
        canvas.clear_fast(COL_BG_BLACK);

        let total_count = total_assets();
        let all_specs = assets();
        let favs = favorite_indices();
        let idx = snap.selected_asset.min(total_count.saturating_sub(1));
        let spec = &all_specs[idx];
        let quote = &snap.active_quote;

        let is_daily_bull = quote.change_pct >= 0.0;
        let daily_accent = if !quote.live {
            COL_CYAN_BRIGHT
        } else if is_daily_bull {
            COL_BULL_BRIGHT
        } else {
            COL_BEAR_BRIGHT
        };
        let badge_bg = if is_daily_bull {
            COL_BULL_BG
        } else {
            COL_BEAR_BG
        };

        draw_polar_arc(canvas, 114, 5, 135.0, 405.0, COL_RING_TRACK);
        if quote.live {
            let active_end = 135.0 + quote.day_range_ratio() * 270.0;
            draw_polar_arc(canvas, 114, 5, 135.0, active_end, daily_accent);

            let rad = active_end * PI / 180.0;
            let nx = 120 + (114.0 * rad.cos()) as i32;
            let ny = 120 + (114.0 * rad.sin()) as i32;
            let _ = Circle::new(Point::new(nx - 4, ny - 4), 9)
                .into_styled(PrimitiveStyle::with_fill(COL_TEXT_WHITE))
                .draw(canvas);
        }

        let mut hdr = StackBuf::<28>::new();
        let hdr_col = if favorites_mode {
            let _ = write!(
                hdr,
                "FAVORI {}/{}",
                (snap.favorite_cursor % favs.len().max(1)) + 1,
                favs.len()
            );
            COL_GOLD_BRIGHT
        } else {
            let _ = write!(hdr, "{} {:02}/{total_count}", spec.group.label(), idx + 1);
            COL_CYAN_BRIGHT
        };
        let _ = Text::with_alignment(
            hdr.as_str(),
            Point::new(120, 32),
            MonoTextStyle::new(&FONT_7X13_BOLD, hdr_col),
            Alignment::Center,
        )
        .draw(canvas);

        let _ = Text::with_alignment(
            spec.display_symbol,
            Point::new(120, 56),
            MonoTextStyle::new(&FONT_10X20, COL_TEXT_WHITE),
            Alignment::Center,
        )
        .draw(canvas);

        if quote.live {
            let mut price_buf = StackBuf::<24>::new();
            write_price(
                &mut price_buf,
                spec.currency,
                quote.price,
                spec.decimals_for_price(quote.price),
            );
            let _ = Text::with_alignment(
                price_buf.as_str(),
                Point::new(120, 82),
                MonoTextStyle::new(&FONT_10X20, COL_TEXT_WHITE),
                Alignment::Center,
            )
            .draw(canvas);

            let pill_rect = RoundedRectangle::with_equal_corners(
                Rectangle::new(Point::new(28, 90), Size::new(184, 26)),
                Size::new(10, 10),
            );
            let _ = pill_rect
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(badge_bg)
                        .stroke_color(daily_accent)
                        .stroke_width(2)
                        .build(),
                )
                .draw(canvas);

            let mut daily_buf = StackBuf::<24>::new();
            let _ = write!(daily_buf, "24S: {:+.2}%", quote.change_pct);
            let _ = Text::with_alignment(
                daily_buf.as_str(),
                Point::new(120, 109),
                MonoTextStyle::new(&FONT_10X20, daily_accent),
                Alignment::Center,
            )
            .draw(canvas);

            let mut m15_buf = StackBuf::<16>::new();
            let _ = write!(m15_buf, "15d:{:+.2}%", quote.change_15m_pct);
            let m15_col = if quote.change_15m_pct >= 0.0 {
                COL_BULL_BRIGHT
            } else {
                COL_BEAR_BRIGHT
            };
            let _ = Text::with_alignment(
                m15_buf.as_str(),
                Point::new(66, 132),
                MonoTextStyle::new(&FONT_7X13_BOLD, m15_col),
                Alignment::Center,
            )
            .draw(canvas);

            let mut h1_buf = StackBuf::<16>::new();
            let _ = write!(h1_buf, "1sa:{:+.2}%", quote.change_1h_pct);
            let h1_col = if quote.change_1h_pct >= 0.0 {
                COL_BULL_BRIGHT
            } else {
                COL_BEAR_BRIGHT
            };
            let _ = Text::with_alignment(
                h1_buf.as_str(),
                Point::new(174, 132),
                MonoTextStyle::new(&FONT_7X13_BOLD, h1_col),
                Alignment::Center,
            )
            .draw(canvas);
        } else {
            let _ = Text::with_alignment(
                "VERI CEKILIYOR...",
                Point::new(120, 105),
                MonoTextStyle::new(&FONT_9X15_BOLD, COL_GOLD_BRIGHT),
                Alignment::Center,
            )
            .draw(canvas);
        }

        self.draw_sparkline_box(canvas, quote, daily_accent, is_daily_bull);
    }

    // =========================================================================
    // 4. MENU 4: SES & WHATSAPP ALARM LAB
    // =========================================================================
    fn render_sound_lab(&self, canvas: &mut PsramCanvas, snap: &UiSnapshot) {
        canvas.clear_fast(COL_BG_BLACK);
        draw_full_ring(canvas, 115, 4, COL_BEAR_BRIGHT);

        let _ = Text::with_alignment(
            "SES & WHATSAPP",
            Point::new(120, 32),
            MonoTextStyle::new(&FONT_7X13_BOLD, COL_GOLD_BRIGHT),
            Alignment::Center,
        )
        .draw(canvas);

        let _ = Text::with_alignment(
            snap.whatsapp_state.label(),
            Point::new(120, 46),
            MonoTextStyle::new(&FONT_6X13_BOLD, COL_CYAN_BRIGHT),
            Alignment::Center,
        )
        .draw(canvas);

        for (i, act) in SoundMenuAction::ALL.iter().enumerate() {
            let is_sel = i == snap.sound_menu_index;
            let y = SOUND_TEXT_Y_START + (i as i32) * SOUND_STRIDE;

            if is_sel {
                let box_rect = RoundedRectangle::with_equal_corners(
                    Rectangle::new(
                        Point::new(22, y - SOUND_BOX_OFFSET_TOP),
                        Size::new(196, SOUND_BOX_HEIGHT as u32),
                    ),
                    Size::new(6, 6),
                );
                let _ = box_rect
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(COL_BG_CARD_SEL)
                            .stroke_color(COL_GOLD_BRIGHT)
                            .stroke_width(2)
                            .build(),
                    )
                    .draw(canvas);
            }

            let col = if is_sel {
                COL_GOLD_BRIGHT
            } else {
                COL_TEXT_WHITE
            };
            let _ = Text::with_alignment(
                act.label(),
                Point::new(120, y),
                MonoTextStyle::new(&FONT_7X13_BOLD, col),
                Alignment::Center,
            )
            .draw(canvas);
        }
    }

    fn draw_sparkline_box(
        &self,
        canvas: &mut PsramCanvas,
        quote: &AssetQuote,
        accent: Rgb565,
        is_daily_bull: bool,
    ) {
        let chart_x: i32 = 34;
        let chart_y: i32 = 142;
        let chart_w: i32 = 172;
        let chart_h: i32 = 54;

        let _ = Line::new(
            Point::new(chart_x, chart_y + chart_h / 2),
            Point::new(chart_x + chart_w, chart_y + chart_h / 2),
        )
        .into_styled(PrimitiveStyle::with_stroke(COL_RING_TRACK, 1))
        .draw(canvas);

        let pts = quote.sparkline_slice();
        if pts.len() < 2 {
            return;
        }

        let (min_v, max_v) = pts
            .iter()
            .fold((f32::MAX, f32::MIN), |(mn, mx), &v| (mn.min(v), mx.max(v)));
        let span = (max_v - min_v).max(1e-5);
        let fill_col = if is_daily_bull {
            COL_BULL_BG
        } else {
            COL_BEAR_BG
        };

        let n = pts.len();
        let mut prev_px = chart_x;
        let mut prev_py = chart_y + chart_h / 2;

        for (i, &val) in pts.iter().enumerate() {
            let norm = ((val - min_v) / span).clamp(0.0, 1.0);
            let px = chart_x + ((i as i32) * chart_w) / ((n - 1) as i32);
            let py = chart_y + chart_h - 4 - (norm * ((chart_h - 8) as f32)) as i32;

            for fy in (py + 1)..(chart_y + chart_h) {
                if (fy + px) % 2 == 0 {
                    canvas.set_pixel(px, fy, fill_col);
                }
            }

            if i > 0 {
                let _ = Line::new(Point::new(prev_px, prev_py), Point::new(px, py))
                    .into_styled(PrimitiveStyle::with_stroke(accent, 2))
                    .draw(canvas);
            }
            prev_px = px;
            prev_py = py;
        }

        let pulse_r = if (self.frame_tick / 4) % 2 == 0 { 4 } else { 2 };
        let _ = Circle::new(
            Point::new(prev_px - pulse_r, prev_py - pulse_r),
            (pulse_r * 2 + 1) as u32,
        )
        .into_styled(PrimitiveStyle::with_fill(COL_TEXT_WHITE))
        .draw(canvas);
    }

    fn render_top_anomaly_toast(&self, canvas: &mut PsramCanvas, ev: &AnomalyEvent) {
        let flash_on = (self.frame_tick / 3) % 2 == 0;
        let is_bull = ev.kind.is_bullish();
        let (primary_col, bg_col) = if is_bull {
            (COL_BULL_BRIGHT, COL_BULL_BG)
        } else {
            (COL_BEAR_BRIGHT, COL_BEAR_BG)
        };

        if flash_on {
            draw_full_ring(canvas, 114, 6, primary_col);
        }

        let spec = &assets()[ev.asset_index];
        let toast_rect = RoundedRectangle::with_equal_corners(
            Rectangle::new(Point::new(36, 10), Size::new(168, 22)),
            Size::new(8, 8),
        );
        let _ = toast_rect
            .into_styled(
                PrimitiveStyleBuilder::new()
                    .fill_color(bg_col)
                    .stroke_color(primary_col)
                    .stroke_width(2)
                    .build(),
            )
            .draw(canvas);

        let mut msg = StackBuf::<28>::new();
        let _ = write!(
            msg,
            "! {} 15d:{:+.1}% !",
            spec.display_symbol, ev.change_15m_pct
        );
        let _ = Text::with_alignment(
            msg.as_str(),
            Point::new(120, 26),
            MonoTextStyle::new(&FONT_7X13_BOLD, COL_TEXT_WHITE),
            Alignment::Center,
        )
        .draw(canvas);
    }
}

/// Fast integer-Bresenham full 360° ring using `embedded_graphics::primitives::Circle` (zero trig calls).
#[inline]
fn draw_full_ring(canvas: &mut PsramCanvas, radius: u32, thickness: u32, color: Rgb565) {
    let top_left = 120 - (radius as i32);
    let _ = Circle::new(Point::new(top_left, top_left), radius * 2)
        .into_styled(PrimitiveStyle::with_stroke(color, thickness))
        .draw(canvas);
}

fn draw_polar_arc(
    canvas: &mut PsramCanvas,
    radius: i32,
    thickness: i32,
    start_deg: f32,
    end_deg: f32,
    color: Rgb565,
) {
    const CX: i32 = 120;
    const CY: i32 = 120;
    let mut deg = start_deg;
    let step = 1.5f32;
    while deg <= end_deg {
        let rad = deg * PI / 180.0;
        let cos_v = rad.cos();
        let sin_v = rad.sin();
        for dr in -(thickness / 2)..=(thickness / 2) {
            let r = (radius + dr) as f32;
            let x = CX + (r * cos_v) as i32;
            let y = CY + (r * sin_v) as i32;
            canvas.set_pixel(x, y, color);
        }
        deg += step;
    }
}

fn write_price(out: &mut StackBuf<24>, currency: Currency, price: f64, decimals: u8) {
    let _ = match decimals {
        0 => write!(out, "{currency}{price:.0}"),
        1 => write!(out, "{currency}{price:.1}"),
        3 => write!(out, "{currency}{price:.3}"),
        4 => write!(out, "{currency}{price:.4}"),
        _ => write!(out, "{currency}{price:.2}"),
    };
}
