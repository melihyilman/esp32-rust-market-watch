//! # Zero-Copy Portfolio Universe & Typed Application State (`src/portfolio.rs`)
//!
//! - Zero-copy JSON deserialization (`#[serde(borrow)]`) directly from `portfolio.json` in `.rodata`.
//! - No hardcoded company subtitle lookup tables or stringly-typed state fields.
//! - `AssetQuote` is `Copy` using a fixed-size stack array `[f32; SPARKLINE_POINTS]` + `sparkline_len: u8`.

use core::fmt;
use std::sync::OnceLock;

use heapless::Vec;
use serde::Deserialize;

pub const SPARKLINE_POINTS: usize = 32;
const RAW_PORTFOLIO_JSON: &str = include_str!("../portfolio.json");

#[derive(Debug, Deserialize)]
struct RawPortfolioJson<'a> {
    #[serde(borrow, default)]
    dashboard: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    favorites: std::vec::Vec<&'a str>,
    #[serde(borrow)]
    stocks: RawStocksMap<'a>,
    #[serde(borrow, default)]
    crypto: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    forex: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    indices: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    commodities: std::vec::Vec<&'a str>,
}

#[derive(Debug, Deserialize, Default)]
#[allow(non_snake_case)]
struct RawStocksMap<'a> {
    #[serde(borrow, default)]
    NASDAQ: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    NYSE: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    OTC: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    BIST: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    HKEX: std::vec::Vec<&'a str>,
    #[serde(borrow, default)]
    SSE: std::vec::Vec<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MarketGroup {
    Nasdaq,
    Nyse,
    Otc,
    Bist,
    Hkex,
    Sse,
    Crypto,
    Forex,
    Indices,
    Commodities,
}

impl MarketGroup {
    pub const ALL: [Self; 10] = [
        Self::Nasdaq,
        Self::Nyse,
        Self::Otc,
        Self::Bist,
        Self::Hkex,
        Self::Sse,
        Self::Crypto,
        Self::Forex,
        Self::Indices,
        Self::Commodities,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nasdaq => "NASDAQ",
            Self::Nyse => "NYSE",
            Self::Otc => "OTC",
            Self::Bist => "BIST",
            Self::Hkex => "HKEX",
            Self::Sse => "SSE",
            Self::Crypto => "CRYPTO",
            Self::Forex => "FOREX",
            Self::Indices => "INDICES",
            Self::Commodities => "COMMOD",
        }
    }

    pub const fn default_currency(self) -> Currency {
        match self {
            Self::Bist | Self::Forex => Currency::Try,
            Self::Hkex => Currency::Hkd,
            Self::Sse => Currency::Cny,
            Self::Indices => Currency::Points,
            Self::Nasdaq | Self::Nyse | Self::Otc | Self::Crypto | Self::Commodities => {
                Currency::Usd
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Currency {
    Usd,
    Try,
    Hkd,
    Cny,
    Points,
}

impl Currency {
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Usd => "$",
            Self::Try => "TL ",
            Self::Hkd => "HK$",
            Self::Cny => "CNY ",
            Self::Points => "",
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.prefix())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataProvider {
    Binance {
        base: &'static str,
    },
    Yahoo {
        raw: &'static str,
        format: YahooFormat,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum YahooFormat {
    Direct,
    BistIs,
    HkexHk,
    SseSs,
    ForexPair,
    CaretIndex,
    SpotSilverFutures,
    ClassShareHyphen,
}

impl DataProvider {
    pub fn write_ticker(&self, out: &mut impl fmt::Write) -> fmt::Result {
        match *self {
            Self::Binance { base } => write!(out, "{base}USDT"),
            Self::Yahoo { raw, format } => match format {
                YahooFormat::Direct => out.write_str(raw),
                YahooFormat::BistIs => write!(out, "{raw}.IS"),
                YahooFormat::HkexHk => write!(out, "{raw}.HK"),
                YahooFormat::SseSs => write!(out, "{raw}.SS"),
                YahooFormat::ForexPair => {
                    for ch in raw.chars().filter(|&c| c != '/') {
                        out.write_char(ch)?;
                    }
                    out.write_str("=X")
                }
                YahooFormat::CaretIndex => {
                    let clean = raw.trim_start_matches('^');
                    write!(out, "%5E{clean}")
                }
                YahooFormat::SpotSilverFutures => out.write_str("SI=F"),
                YahooFormat::ClassShareHyphen => {
                    let prefix = &raw[..raw.len().saturating_sub(1)];
                    let class_ch = raw
                        .chars()
                        .last()
                        .unwrap_or('A')
                        .to_ascii_uppercase();
                    write!(out, "{prefix}-{class_ch}")
                }
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AssetSpec {
    pub index: usize,
    pub raw_key: &'static str,
    pub display_symbol: &'static str,
    pub group: MarketGroup,
    pub currency: Currency,
    pub is_favorite: bool,
    pub is_volatility_index: bool,
    pub provider: DataProvider,
}

impl AssetSpec {
    /// Dynamically determines decimal places from live price magnitude and market group.
    #[inline]
    pub fn decimals_for_price(&self, price: f64) -> u8 {
        match self.group {
            MarketGroup::Forex | MarketGroup::Otc => 4,
            MarketGroup::Commodities => 1,
            _ if price >= 10_000.0 => 0,
            _ if price > 0.0 && price < 1.0 => 4,
            _ => 2,
        }
    }
}

pub struct PortfolioCatalog {
    pub assets: std::vec::Vec<AssetSpec>,
    pub dashboard_indices: std::vec::Vec<usize>,
    pub favorite_indices: std::vec::Vec<usize>,
}

static CATALOG: OnceLock<PortfolioCatalog> = OnceLock::new();

pub fn catalog() -> &'static PortfolioCatalog {
    CATALOG.get_or_init(|| parse_portfolio_json(RAW_PORTFOLIO_JSON))
}

pub fn assets() -> &'static [AssetSpec] {
    &catalog().assets
}

pub fn total_assets() -> usize {
    catalog().assets.len()
}

pub fn dashboard_indices() -> &'static [usize] {
    &catalog().dashboard_indices
}

pub fn favorite_indices() -> &'static [usize] {
    &catalog().favorite_indices
}

fn parse_portfolio_json(json_text: &'static str) -> PortfolioCatalog {
    let parsed: RawPortfolioJson<'static> =
        serde_json::from_str(json_text).expect("Invalid portfolio.json syntax");

    let fav_set = &parsed.favorites;
    let mut specs = std::vec::Vec::new();

    let mut push_group = |symbols: &[&'static str], group: MarketGroup| {
        for &sym in symbols {
            let trimmed = sym.trim();
            if trimmed.is_empty() {
                continue;
            }
            let index = specs.len();
            let is_fav = fav_set
                .iter()
                .any(|f| f.trim().eq_ignore_ascii_case(trimmed));
            specs.push(build_asset_spec(index, trimmed, group, is_fav));
        }
    };

    push_group(&parsed.stocks.NASDAQ, MarketGroup::Nasdaq);
    push_group(&parsed.stocks.NYSE, MarketGroup::Nyse);
    push_group(&parsed.stocks.OTC, MarketGroup::Otc);
    push_group(&parsed.stocks.BIST, MarketGroup::Bist);
    push_group(&parsed.stocks.HKEX, MarketGroup::Hkex);
    push_group(&parsed.stocks.SSE, MarketGroup::Sse);
    push_group(&parsed.crypto, MarketGroup::Crypto);
    push_group(&parsed.forex, MarketGroup::Forex);
    push_group(&parsed.indices, MarketGroup::Indices);
    push_group(&parsed.commodities, MarketGroup::Commodities);

    let resolve_indices = |keys: &[&'static str]| -> std::vec::Vec<usize> {
        keys.iter()
            .filter_map(|&k| {
                let target = k.trim();
                specs.iter().find(|s| {
                    s.raw_key.eq_ignore_ascii_case(target)
                        || s.display_symbol.eq_ignore_ascii_case(target)
                })
            })
            .map(|s| s.index)
            .collect()
    };

    let mut dashboard_indices = resolve_indices(&parsed.dashboard);
    if dashboard_indices.is_empty() {
        dashboard_indices.extend(0..specs.len().min(3));
    }
    let favorite_indices = resolve_indices(&parsed.favorites);

    PortfolioCatalog {
        assets: specs,
        dashboard_indices,
        favorite_indices,
    }
}

fn build_asset_spec(
    index: usize,
    raw_sym: &'static str,
    group: MarketGroup,
    is_favorite: bool,
) -> AssetSpec {
    let provider = match group {
        MarketGroup::Crypto => {
            let base = raw_sym.split('/').next().unwrap_or(raw_sym);
            DataProvider::Binance { base }
        }
        MarketGroup::Bist => DataProvider::Yahoo {
            raw: raw_sym,
            format: YahooFormat::BistIs,
        },
        MarketGroup::Hkex => DataProvider::Yahoo {
            raw: raw_sym,
            format: YahooFormat::HkexHk,
        },
        MarketGroup::Sse => DataProvider::Yahoo {
            raw: raw_sym,
            format: YahooFormat::SseSs,
        },
        MarketGroup::Forex => DataProvider::Yahoo {
            raw: raw_sym,
            format: YahooFormat::ForexPair,
        },
        MarketGroup::Indices => DataProvider::Yahoo {
            raw: raw_sym,
            format: YahooFormat::CaretIndex,
        },
        MarketGroup::Commodities => {
            if raw_sym.starts_with("XAU") {
                // Use Binance 24/7 Spot Gold (PAXGUSDT = 1:1 Fine Troy Oz XAU/USD) to avoid
                // Yahoo Finance GC=F COMEX futures contract rollover jumps & stale intraday arrays
                DataProvider::Binance { base: "PAXG" }
            } else if raw_sym.starts_with("XAG") {
                DataProvider::Yahoo {
                    raw: raw_sym,
                    format: YahooFormat::SpotSilverFutures,
                }
            } else {
                DataProvider::Yahoo {
                    raw: raw_sym,
                    format: YahooFormat::Direct,
                }
            }
        }
        MarketGroup::Nasdaq | MarketGroup::Nyse | MarketGroup::Otc => {
            let has_lowercase_class = raw_sym.len() >= 4
                && raw_sym
                    .as_bytes()
                    .last()
                    .is_some_and(|b| b.is_ascii_lowercase());
            let format = if has_lowercase_class {
                YahooFormat::ClassShareHyphen
            } else {
                YahooFormat::Direct
            };
            DataProvider::Yahoo {
                raw: raw_sym,
                format,
            }
        }
    };

    let display_symbol = match (group, raw_sym) {
        (MarketGroup::Indices, "NDX") => "NASDAQ",
        (MarketGroup::Commodities, s) if s.starts_with("XAU") => "GOLD",
        _ => raw_sym,
    };

    let is_volatility_index =
        group == MarketGroup::Indices && raw_sym.eq_ignore_ascii_case("VIX");

    AssetSpec {
        index,
        raw_key: raw_sym,
        display_symbol,
        group,
        currency: group.default_currency(),
        is_favorite,
        is_volatility_index,
        provider,
    }
}

/// Live market quote & 15m/1h intraday statistical state (`Copy`, zero heap allocation).
#[derive(Debug, Clone, Copy)]
pub struct AssetQuote {
    pub live: bool,
    pub market_open: bool,
    pub price: f64,
    pub prev_close: f64,
    pub change_pct: f32,
    pub change_15m_pct: f32,
    pub change_1h_pct: f32,
    pub day_high: f64,
    pub day_low: f64,
    pub sparkline: [f32; SPARKLINE_POINTS],
    pub sparkline_len: u8,
    pub rolling_zscore: f32,
    pub velocity_pct: f32,
    pub last_update_epoch: u64,
    pub last_kline_sync_epoch: u64,
    pub anomaly_count: u16,
}

impl Default for AssetQuote {
    fn default() -> Self {
        Self {
            live: false,
            market_open: false,
            price: 0.0,
            prev_close: 0.0,
            change_pct: 0.0,
            change_15m_pct: 0.0,
            change_1h_pct: 0.0,
            day_high: 0.0,
            day_low: 0.0,
            sparkline: [0.0; SPARKLINE_POINTS],
            sparkline_len: 0,
            rolling_zscore: 0.0,
            velocity_pct: 0.0,
            last_update_epoch: 0,
            last_kline_sync_epoch: 0,
            anomaly_count: 0,
        }
    }
}

impl AssetQuote {
    #[inline]
    pub fn sparkline_slice(&self) -> &[f32] {
        &self.sparkline[..(self.sparkline_len as usize).min(SPARKLINE_POINTS)]
    }

    pub fn day_range_ratio(&self) -> f32 {
        let span = self.day_high - self.day_low;
        if !self.live || span <= 1e-6 {
            0.5
        } else {
            ((self.price - self.day_low) / span).clamp(0.0, 1.0) as f32
        }
    }

    pub fn push_history_point(&mut self, pt: f32) {
        if pt <= 0.0 || !pt.is_finite() {
            return;
        }
        let len = (self.sparkline_len as usize).min(SPARKLINE_POINTS);
        if len < SPARKLINE_POINTS {
            self.sparkline[len] = pt;
            self.sparkline_len = (len + 1) as u8;
        } else {
            self.sparkline.copy_within(1..SPARKLINE_POINTS, 0);
            self.sparkline[SPARKLINE_POINTS - 1] = pt;
        }
    }

    /// Recomputes 15m and 1h deltas from a verified 15-minute candle buffer where `sparkline[n-1]`
    /// is the live in-progress 15m candle, `sparkline[n-2]` is the 15m-ago close, and `sparkline[n-5]`
    /// is the 1h-ago (4x15m) close. Only valid when `market_open` is true.
    pub fn recompute_active_15m_windows(&mut self) {
        if !self.market_open {
            self.change_15m_pct = 0.0;
            self.change_1h_pct = 0.0;
            return;
        }
        let n = (self.sparkline_len as usize).min(SPARKLINE_POINTS);
        if n < 2 {
            return;
        }
        let cur = self.price as f32;
        let p15 = self.sparkline[n - 2];
        if p15 > 1e-6 {
            self.change_15m_pct = ((cur - p15) / p15) * 100.0;
        }
        if n >= 5 {
            let p1h = self.sparkline[n - 5];
            if p1h > 1e-6 {
                self.change_1h_pct = ((cur - p1h) / p1h) * 100.0;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MenuTab {
    Dashboard,
    AllAssets,
    Favorites,
    SoundAndAlarms,
}

impl MenuTab {
    pub const ALL: [Self; 4] = [
        Self::Dashboard,
        Self::AllAssets,
        Self::Favorites,
        Self::SoundAndAlarms,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Dashboard => "1. DASHBOARD",
            Self::AllAssets => "2. TUM LISTE (42)",
            Self::Favorites => "3. FAVORILER (5)",
            Self::SoundAndAlarms => "4. SES & ALARM",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundMenuAction {
    SendWhatsAppTestAlert,
    PlayCrashSiren,
    PlayBullArpeggio,
    PlayVixSonar,
    SimulateFavoriteCrash,
    ToggleMute,
    BackToMainMenu,
}

impl SoundMenuAction {
    pub const ALL: [Self; 7] = [
        Self::SendWhatsAppTestAlert,
        Self::PlayCrashSiren,
        Self::PlayBullArpeggio,
        Self::PlayVixSonar,
        Self::SimulateFavoriteCrash,
        Self::ToggleMute,
        Self::BackToMainMenu,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SendWhatsAppTestAlert => "1. WHATSAPP TEST AT",
            Self::PlayCrashSiren => "2. CRASH SIREN CAL",
            Self::PlayBullArpeggio => "3. PUMP ARPEJ CAL",
            Self::PlayVixSonar => "4. VIX SONAR CAL",
            Self::SimulateFavoriteCrash => "5. FAVORI CRASH TEST",
            Self::ToggleMute => "6. SES AC / KAPAT",
            Self::BackToMainMenu => "7. ANA MENUYE DON",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiStatus {
    Booting,
    Connecting { attempt: u32 },
    Connected { ip: [u8; 4], rssi: i32 },
    Error(WifiErrorKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WifiErrorKind {
    MissingEnvConfig,
    HardwareInit,
    WrapFailed,
    AuthOrTimeout,
}

impl WifiErrorKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingEnvConfig => ".env WIFI_SSID GIR",
            Self::HardwareInit => "WIFI DONANIM HATASI",
            Self::WrapFailed => "WIFI DRIVER HATASI",
            Self::AuthOrTimeout => "WIFI TEKRAR DENENIYOR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WhatsAppState {
    MissingConfig,
    Ready,
    Queued,
    Sending,
    SentOk,
    Failed,
}

impl WhatsAppState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingConfig => "WA: .env Token/ID Gir",
            Self::Ready => "WA: Meta Cloud Hazir",
            Self::Queued => "WA: Kuyruga Alindi...",
            Self::Sending => "WA: Gonderiliyor...",
            Self::SentOk => "WA: Mesaj Gitti! OK",
            Self::Failed => "WA Hata: Token/ID Bak",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WatchScreen {
    MainMenu,
    Dashboard,
    AllAssets,
    Favorites,
    SoundLab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AnomalyTimeframe {
    Min15,
    Hour1,
    ZScore15m,
    Test15m,
}

impl AnomalyTimeframe {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Min15 => "15m",
            Self::Hour1 => "1h",
            Self::ZScore15m => "15m-Z",
            Self::Test15m => "15m-TEST",
        }
    }
}

impl fmt::Display for AnomalyTimeframe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AnomalyEvent {
    pub asset_index: usize,
    pub kind: AnomalyKind,
    pub timeframe: AnomalyTimeframe,
    pub price: f64,
    pub change_15m_pct: f32,
    pub change_1h_pct: f32,
    pub change_24h_pct: f32,
    pub zscore: f32,
    pub timestamp_epoch: u64,
    pub acknowledged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AnomalyKind {
    FlashSpike,
    FlashCrash,
    VolatilityBreakout,
    VixFearSurge,
}

impl AnomalyKind {
    pub const fn title(self) -> &'static str {
        match self {
            Self::FlashSpike => "15m/1h SPIKE",
            Self::FlashCrash => "15m/1h CRASH!",
            Self::VolatilityBreakout => "VOL BREAKOUT",
            Self::VixFearSurge => "VIX FEAR SURGE",
        }
    }

    pub const fn url_slug(self) -> &'static str {
        match self {
            Self::FlashSpike => "15m_SPIKE",
            Self::FlashCrash => "15m_CRASH",
            Self::VolatilityBreakout => "VOL_BREAKOUT",
            Self::VixFearSurge => "VIX_SURGE",
        }
    }

    pub const fn is_bullish(self) -> bool {
        matches!(self, Self::FlashSpike)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WallClock {
    pub synced: bool,
    pub hour: u8,
    pub min: u8,
    pub sec: u8,
}

pub struct SharedPortfolioState {
    pub wifi: WifiStatus,
    pub quotes: std::vec::Vec<AssetQuote>,
    pub active_screen: WatchScreen,
    pub menu_index: usize,
    pub sound_menu_index: usize,
    pub selected_asset: usize,
    pub favorite_cursor: usize,
    pub dashboard_cursor: usize,
    pub synced_count: usize,
    pub total_http_ok: u32,
    pub total_http_err: u32,
    pub active_anomaly: Option<AnomalyEvent>,
    pub recent_anomalies: Vec<AnomalyEvent, 8>,
    pub audio_muted: bool,
    pub force_refresh_requested: bool,
    pub whatsapp_test_requested: bool,
    pub whatsapp_state: WhatsAppState,
    pub clock: WallClock,
}

impl Default for SharedPortfolioState {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedPortfolioState {
    pub fn new() -> Self {
        let count = total_assets();
        let mut quotes = std::vec::Vec::with_capacity(count);
        quotes.resize_with(count, AssetQuote::default);

        let has_meta_cloud = !env!("WHATSAPP_TOKEN").trim().is_empty()
            && !env!("WHATSAPP_PHONE_ID").trim().is_empty()
            && !env!("WHATSAPP_TO_PHONE").trim().is_empty();
        let has_callmebot = !env!("ALERT_WHATSAPP_PHONE").trim().is_empty()
            && !env!("ALERT_WHATSAPP_APIKEY").trim().is_empty();

        let whatsapp_state = if has_meta_cloud || has_callmebot {
            WhatsAppState::Ready
        } else {
            WhatsAppState::MissingConfig
        };

        Self {
            wifi: WifiStatus::Booting,
            quotes,
            active_screen: WatchScreen::MainMenu,
            menu_index: 0,
            sound_menu_index: 0,
            selected_asset: 0,
            favorite_cursor: 0,
            dashboard_cursor: 0,
            synced_count: 0,
            total_http_ok: 0,
            total_http_err: 0,
            active_anomaly: None,
            recent_anomalies: Vec::new(),
            audio_muted: false,
            force_refresh_requested: false,
            whatsapp_test_requested: false,
            whatsapp_state,
            clock: WallClock::default(),
        }
    }

    pub fn current_favorite_asset_index(&self) -> usize {
        let favs = favorite_indices();
        if favs.is_empty() {
            0
        } else {
            favs[self.favorite_cursor % favs.len()]
        }
    }

    pub fn step_menu(&mut self, delta: isize) {
        self.menu_index = wrap_step(self.menu_index, MenuTab::ALL.len(), delta);
    }

    pub fn step_sound_menu(&mut self, delta: isize) {
        self.sound_menu_index = wrap_step(self.sound_menu_index, SoundMenuAction::ALL.len(), delta);
    }

    pub fn step_favorite(&mut self, delta: isize) {
        let favs = favorite_indices();
        if !favs.is_empty() {
            self.favorite_cursor = wrap_step(self.favorite_cursor, favs.len(), delta);
            self.selected_asset = self.current_favorite_asset_index();
        }
    }

    pub fn step_dashboard(&mut self, delta: isize) {
        let dash = dashboard_indices();
        if !dash.is_empty() {
            self.dashboard_cursor = wrap_step(self.dashboard_cursor, dash.len(), delta);
        }
    }

    pub fn step_asset(&mut self, delta: isize) {
        let total = total_assets();
        if total > 0 {
            self.selected_asset = wrap_step(self.selected_asset, total, delta);
        }
    }

    pub fn step_group(&mut self, delta: isize) {
        let all_specs = assets();
        if all_specs.is_empty() {
            return;
        }
        let current_group = all_specs[self.selected_asset].group;
        let cur_idx = MarketGroup::ALL
            .iter()
            .position(|&g| g == current_group)
            .unwrap_or(0);
        let next_group = MarketGroup::ALL[wrap_step(cur_idx, MarketGroup::ALL.len(), delta)];

        if let Some(first_asset) = all_specs.iter().find(|a| a.group == next_group) {
            self.selected_asset = first_asset.index;
        }
    }
}

#[inline]
const fn wrap_step(current: usize, len: usize, delta: isize) -> usize {
    let l = len as isize;
    (((current as isize + delta) % l + l) % l) as usize
}
