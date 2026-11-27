//! # Idiomatic Zero-Copy Wi-Fi Manager, Live Market Fetcher & Alert Dispatcher (`src/network.rs`)
//!
//! - **Zero `serde_json::Value`**: Both Binance 24hr ticker, Binance 15m klines (`BinanceKlineClose` custom `SeqAccess` visitor),
//!   and Yahoo Finance v8 chart responses deserialize directly into typed structures without allocating a DOM tree.
//! - **100% Safe `StackBuf<N>`**: No `unsafe` UTF-8 conversion; uses `core::str::from_utf8`.
//! - **Short Critical Sections**: Network HTTP I/O and DSP anomaly evaluation run outside the shared state mutex lock.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::SyncSender, Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use embedded_svc::{
    http::{client::Client as HttpClient, Method},
    wifi::{AuthMethod, ClientConfiguration, Configuration as WifiConfig},
};
use esp_idf_hal::{delay::FreeRtos, modem::Modem};
use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    http::client::{Configuration as HttpConfig, EspHttpConnection},
    nvs::EspDefaultNvsPartition,
    sntp::{EspSntp, SyncStatus},
    wifi::{BlockingWifi, EspWifi},
};
use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;

use crate::{
    anomaly::AnomalyEngine,
    audio::AudioCommand,
    portfolio::{
        assets, dashboard_indices, favorite_indices, total_assets, AnomalyEvent, AnomalyKind,
        AnomalyTimeframe, AssetQuote, AssetSpec, DataProvider, SharedPortfolioState, WallClock,
        WhatsAppState, WifiErrorKind, WifiStatus, SPARKLINE_POINTS,
    },
};

/// Stack-allocated fixed-size UTF-8 formatter buffer.
pub struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for StackBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> StackBuf<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        if bytes.len() > avail {
            return Err(fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

// ==================== TYPED SERDE API RESPONSE SCHEMAS ====================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinanceTickerResp<'a> {
    #[serde(borrow)]
    last_price: &'a str,
    #[serde(borrow, default)]
    price_change_percent: &'a str,
    #[serde(borrow, default)]
    high_price: &'a str,
    #[serde(borrow, default)]
    low_price: &'a str,
    #[serde(borrow, default)]
    prev_close_price: &'a str,
}

/// Zero-allocation custom sequence deserializer for a Binance Kline array row:
/// `[open_time, open, high, low, close, volume, ...]` -> extracts only index 4 (`close` price as `f32`).
struct BinanceKlineClose(f32);

impl<'de> Deserialize<'de> for BinanceKlineClose {
    fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KlineVisitor;

        impl<'de> Visitor<'de> for KlineVisitor {
            type Value = BinanceKlineClose;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a Binance kline array")
            }

            fn visit_seq<A>(self, mut seq: A) -> core::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                for _ in 0..4 {
                    let _: Option<IgnoredAny> = seq.next_element()?;
                }
                let close_str: &str = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(4, &self))?;
                let close_val = close_str.parse::<f32>().unwrap_or(0.0);
                while let Some(IgnoredAny) = seq.next_element()? {}
                Ok(BinanceKlineClose(close_val))
            }
        }

        deserializer.deserialize_seq(KlineVisitor)
    }
}

/// Zero-heap stack array deserializer for up to `SPARKLINE_POINTS` Binance klines.
struct BinanceKlineSeries {
    points: [f32; SPARKLINE_POINTS],
    len: usize,
}

impl<'de> Deserialize<'de> for BinanceKlineSeries {
    fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SeriesVisitor;

        impl<'de> Visitor<'de> for SeriesVisitor {
            type Value = BinanceKlineSeries;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of Binance kline rows")
            }

            fn visit_seq<A>(self, mut seq: A) -> core::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut points = [0.0f32; SPARKLINE_POINTS];
                let mut len = 0usize;
                while let Some(BinanceKlineClose(val)) = seq.next_element()? {
                    if len < SPARKLINE_POINTS {
                        points[len] = val;
                        len += 1;
                    }
                }
                Ok(BinanceKlineSeries { points, len })
            }
        }

        deserializer.deserialize_seq(SeriesVisitor)
    }
}

#[derive(Deserialize)]
struct YahooChartResp {
    chart: YahooChartInner,
}

#[derive(Deserialize)]
struct YahooChartInner {
    result: Option<std::vec::Vec<YahooChartResult>>,
}

#[derive(Deserialize)]
struct YahooChartResult {
    meta: YahooMeta,
    #[serde(default)]
    timestamp: std::vec::Vec<u64>,
    #[serde(default)]
    indicators: YahooIndicators,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct YahooMeta {
    regular_market_price: Option<f64>,
    regular_market_time: Option<u64>,
    chart_previous_close: Option<f64>,
    previous_close: Option<f64>,
    regular_market_day_high: Option<f64>,
    regular_market_day_low: Option<f64>,
}

#[derive(Deserialize, Default)]
struct YahooIndicators {
    #[serde(default)]
    quote: std::vec::Vec<YahooQuoteSeries>,
}

#[derive(Deserialize, Default)]
struct YahooQuoteSeries {
    #[serde(default)]
    close: std::vec::Vec<Option<f64>>,
}

// ==================== NETWORK & MARKET WORKER ====================

pub fn run_network_and_market_worker(
    modem: Modem,
    sysloop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    state: Arc<Mutex<SharedPortfolioState>>,
    audio_tx: SyncSender<AudioCommand>,
) {
    let ssid_raw = env!("WIFI_SSID").trim();
    let pass_raw = env!("WIFI_PASS").trim();
    let poll_secs: u64 = env!("POLL_INTERVAL_SECS").parse().unwrap_or(10).max(5);

    let mut wifi = match EspWifi::new(modem, sysloop.clone(), Some(nvs)) {
        Ok(esp_wifi) => match BlockingWifi::wrap(esp_wifi, sysloop) {
            Ok(bw) => bw,
            Err(e) => {
                set_wifi_error(&state, WifiErrorKind::WrapFailed);
                log::error!("BlockingWifi wrap error: {:?}", e);
                return;
            }
        },
        Err(e) => {
            set_wifi_error(&state, WifiErrorKind::HardwareInit);
            log::error!("EspWifi init error: {:?}", e);
            return;
        }
    };

    let mut attempt: u32 = 0;
    let mut sntp_instance: Option<EspSntp<'static>> = None;
    let mut anomaly_engine = AnomalyEngine::new();
    let mut next_cursor: usize = 0;
    let all_specs = assets();
    let total_count = total_assets();

    loop {
        if !wifi.is_connected().unwrap_or(false) {
            attempt = attempt.saturating_add(1);
            if let Ok(mut st) = state.lock() {
                st.wifi = WifiStatus::Connecting { attempt };
            }

            if ssid_raw.is_empty() {
                set_wifi_error(&state, WifiErrorKind::MissingEnvConfig);
                FreeRtos::delay_ms(3000);
                continue;
            }

            let auth_method = if pass_raw.is_empty() {
                AuthMethod::None
            } else {
                AuthMethod::WPA2Personal
            };

            let mut client_cfg = ClientConfiguration {
                auth_method,
                ..Default::default()
            };
            let _ = client_cfg.ssid.push_str(&ssid_raw[..ssid_raw.len().min(32)]);
            let _ = client_cfg
                .password
                .push_str(&pass_raw[..pass_raw.len().min(64)]);

            let _ = wifi.set_configuration(&WifiConfig::Client(client_cfg));
            if !wifi.is_started().unwrap_or(false) {
                let _ = wifi.start();
            }

            match wifi.connect().and_then(|_| wifi.wait_netif_up()) {
                Ok(_) => {
                    let ip = get_ip_octets(&wifi);
                    let rssi = get_wifi_rssi();
                    log::info!(
                        "Wi-Fi Connected! SSID={} IP={}.{}.{}.{} RSSI={}dBm",
                        ssid_raw,
                        ip[0],
                        ip[1],
                        ip[2],
                        ip[3],
                        rssi
                    );

                    if sntp_instance.is_none() {
                        sntp_instance = EspSntp::new_default().ok();
                    }

                    let _ = audio_tx.try_send(AudioCommand::ConfirmChime);

                    if let Ok(mut st) = state.lock() {
                        st.wifi = WifiStatus::Connected { ip, rssi };
                    }
                }
                Err(e) => {
                    log::warn!("Wi-Fi connect attempt #{} failed: {:?}", attempt, e);
                    set_wifi_error(&state, WifiErrorKind::AuthOrTimeout);
                    FreeRtos::delay_ms(3000);
                    continue;
                }
            }
        } else {
            let ip = get_ip_octets(&wifi);
            let rssi = get_wifi_rssi();
            let clock = read_wall_clock(sntp_instance.as_ref());
            if let Ok(mut st) = state.lock() {
                st.wifi = WifiStatus::Connected { ip, rssi };
                st.clock = clock;
            }
        }

        check_and_send_whatsapp_test(&state);

        let selected_idx = state
            .lock()
            .map(|st| st.selected_asset)
            .unwrap_or(0)
            .min(total_count.saturating_sub(1));

        let mut batch_indices: heapless::Vec<usize, 14> = heapless::Vec::new();
        let _ = batch_indices.push(selected_idx);

        for &d_idx in dashboard_indices() {
            if !batch_indices.contains(&d_idx) {
                let _ = batch_indices.push(d_idx);
            }
        }
        for &f_idx in favorite_indices() {
            if !batch_indices.contains(&f_idx) {
                let _ = batch_indices.push(f_idx);
            }
        }

        while batch_indices.len() < 12 && total_count > 0 {
            let idx = next_cursor % total_count;
            next_cursor = (next_cursor + 1) % total_count;
            if !batch_indices.contains(&idx) {
                let _ = batch_indices.push(idx);
            }
        }

        for &asset_idx in &batch_indices {
            check_and_send_whatsapp_test(&state);

            let spec = &all_specs[asset_idx];
            let prev_quote = state
                .lock()
                .map(|st| st.quotes[asset_idx])
                .unwrap_or_default();
            let now_pre = current_epoch_secs();
            let need_full_history = prev_quote.sparkline_len < 8
                || now_pre.saturating_sub(prev_quote.last_kline_sync_epoch) >= 180;

            match fetch_live_asset(spec, need_full_history) {
                Ok(fetched) => {
                    let now_epoch = current_epoch_secs();

                    // Compute updated quote & evaluate DSP anomaly OUTSIDE the mutex lock
                    let mut updated = prev_quote;
                    updated.live = true;
                    updated.market_open = fetched.market_open;
                    updated.price = fetched.price;
                    updated.prev_close = fetched.prev_close;
                    updated.change_pct = fetched.change_pct;
                    updated.day_high = if prev_quote.live {
                        prev_quote.day_high.max(fetched.day_high).max(fetched.price)
                    } else {
                        fetched.day_high.max(fetched.price)
                    };
                    updated.day_low = if fetched.day_low > 0.0 {
                        fetched.day_low.min(fetched.price)
                    } else {
                        fetched.price
                    };
                    updated.last_update_epoch = now_epoch;

                    if fetched.sparkline_len >= 2 {
                        // Authoritative 15m candle series returned directly by Yahoo or Binance klines
                        updated.sparkline = fetched.sparkline;
                        updated.sparkline_len = fetched.sparkline_len;
                        updated.change_15m_pct = fetched.change_15m_pct;
                        updated.change_1h_pct = fetched.change_1h_pct;
                        updated.last_kline_sync_epoch = now_epoch;
                    } else if updated.sparkline_len >= 2 {
                        // Sub-15m fast tick between Binance kline syncs: update current 15m candle in-place
                        let last = (updated.sparkline_len as usize) - 1;
                        updated.sparkline[last] = fetched.price as f32;
                        updated.recompute_active_15m_windows();
                    } else {
                        updated.push_history_point(fetched.price as f32);
                    }

                    let maybe_ev = anomaly_engine.evaluate(spec, &mut updated, now_epoch);

                    // Commit result under a brief lock
                    if let Ok(mut st) = state.lock() {
                        st.total_http_ok = st.total_http_ok.saturating_add(1);
                        let was_live = st.quotes[asset_idx].live;
                        st.quotes[asset_idx] = updated;
                        if !was_live {
                            st.synced_count = st.quotes.iter().filter(|x| x.live).count();
                        }
                        if let Some(ev) = maybe_ev {
                            st.active_anomaly = Some(ev);
                            if st.recent_anomalies.is_full() {
                                st.recent_anomalies.remove(0);
                            }
                            let _ = st.recent_anomalies.push(ev);
                        }
                    }

                    if let Some(ev) = maybe_ev {
                        log::warn!(
                            "FAVORITE 15m/1h ANOMALY on {}: {} ({}) price={:.2} 15m={:+.2}% 1h={:+.2}% Z={:+.2}",
                            spec.display_symbol,
                            ev.kind.title(),
                            ev.timeframe,
                            ev.price,
                            ev.change_15m_pct,
                            ev.change_1h_pct,
                            ev.zscore
                        );
                        let _ = audio_tx.try_send(AudioCommand::TriggerAnomaly(ev));
                        if let Ok(wa_state) = dispatch_remote_alert(spec, &ev) {
                            if let Ok(mut st) = state.lock() {
                                st.whatsapp_state = wa_state;
                            }
                        }
                    }
                }
                Err(e) => {
                    log::debug!("Fetch error for {}: {:?}", spec.display_symbol, e);
                    if let Ok(mut st) = state.lock() {
                        st.total_http_err = st.total_http_err.saturating_add(1);
                    }
                }
            }

            FreeRtos::delay_ms(90);
        }

        let wait_loops = (poll_secs * 5).max(10);
        for _ in 0..wait_loops {
            check_and_send_whatsapp_test(&state);
            let break_early = state
                .lock()
                .map(|mut st| {
                    if st.force_refresh_requested {
                        st.force_refresh_requested = false;
                        return true;
                    }
                    !st.quotes[st.selected_asset].live
                })
                .unwrap_or(false);
            if break_early {
                break;
            }
            FreeRtos::delay_ms(200);
        }
    }
}

fn check_and_send_whatsapp_test(state: &Arc<Mutex<SharedPortfolioState>>) {
    let fav_info = state.lock().ok().and_then(|mut st| {
        if st.whatsapp_test_requested {
            st.whatsapp_test_requested = false;
            st.whatsapp_state = WhatsAppState::Sending;
            let fav_idx = st.current_favorite_asset_index();
            let q = st.quotes[fav_idx];
            Some((fav_idx, q))
        } else {
            None
        }
    });

    if let Some((fav_idx, mut q)) = fav_info {
        let spec = &assets()[fav_idx];
        // Zero Mock Data: If the favorite asset hasn't been fetched yet, fetch it live now!
        if !q.live {
            if let Ok(live_q) = fetch_live_asset(spec, true) {
                q = live_q;
                if let Ok(mut st) = state.lock() {
                    st.quotes[fav_idx] = live_q;
                    st.synced_count = st.quotes.iter().filter(|x| x.live).count();
                }
            }
        }

        let test_ev = AnomalyEvent {
            asset_index: fav_idx,
            kind: AnomalyKind::FlashCrash,
            timeframe: AnomalyTimeframe::Test15m,
            price: q.price,
            change_15m_pct: q.change_15m_pct,
            change_1h_pct: q.change_1h_pct,
            change_24h_pct: q.change_pct,
            zscore: q.rolling_zscore,
            timestamp_epoch: current_epoch_secs(),
            acknowledged: false,
        };

        let next_state = match dispatch_remote_alert(spec, &test_ev) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("WhatsApp test dispatch error: {:?}", e);
                WhatsAppState::Failed
            }
        };

        if let Ok(mut st) = state.lock() {
            st.whatsapp_state = next_state;
        }
    }
}

fn set_wifi_error(state: &Arc<Mutex<SharedPortfolioState>>, kind: WifiErrorKind) {
    if let Ok(mut st) = state.lock() {
        st.wifi = WifiStatus::Error(kind);
    }
}

fn get_ip_octets(wifi: &BlockingWifi<EspWifi<'_>>) -> [u8; 4] {
    wifi.wifi()
        .sta_netif()
        .get_ip_info()
        .map(|info| info.ip.octets())
        .unwrap_or([0, 0, 0, 0])
}

fn get_wifi_rssi() -> i32 {
    unsafe {
        let mut ap_info: esp_idf_sys::wifi_ap_record_t = core::mem::zeroed();
        if esp_idf_sys::esp_wifi_sta_get_ap_info(&mut ap_info) == esp_idf_sys::ESP_OK {
            ap_info.rssi as i32
        } else {
            -65
        }
    }
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_wall_clock(sntp: Option<&EspSntp<'static>>) -> WallClock {
    let secs = current_epoch_secs();
    if secs > 1_700_000_000 {
        let local = secs + 3 * 3600;
        WallClock {
            synced: true,
            hour: ((local / 3600) % 24) as u8,
            min: ((local / 60) % 60) as u8,
            sec: (local % 60) as u8,
        }
    } else {
        let synced = sntp
            .map(|s| s.get_sync_status() == SyncStatus::Completed)
            .unwrap_or(false);
        WallClock {
            synced,
            hour: 0,
            min: 0,
            sec: 0,
        }
    }
}

fn fetch_live_asset(spec: &AssetSpec, include_sparkline: bool) -> Result<AssetQuote> {
    let mut ticker_buf = StackBuf::<24>::new();
    spec.provider
        .write_ticker(&mut ticker_buf)
        .map_err(|_| anyhow!("Ticker buffer overflow"))?;

    match spec.provider {
        DataProvider::Binance { .. } => {
            fetch_binance_crypto(ticker_buf.as_str(), include_sparkline)
        }
        DataProvider::Yahoo { .. } => fetch_yahoo_chart(ticker_buf.as_str()),
    }
}

fn http_get_raw(url: &str) -> Result<std::vec::Vec<u8>> {
    let http_cfg = HttpConfig {
        use_global_ca_store: true,
        crt_bundle_attach: Some(esp_idf_sys::esp_crt_bundle_attach),
        timeout: Some(core::time::Duration::from_secs(7)),
        buffer_size: Some(4096),
        buffer_size_tx: Some(1024),
        ..Default::default()
    };

    let conn = EspHttpConnection::new(&http_cfg)?;
    let mut client = HttpClient::wrap(conn);
    let headers = [
        (
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
        ),
        ("Accept", "application/json, text/plain, */*"),
    ];
    let request = client.request(Method::Get, url, &headers)?;
    let mut response = request.submit()?;
    let status = response.status();
    if !(200..300).contains(&status) {
        return Err(anyhow!("HTTP status {}", status));
    }

    let mut body = std::vec::Vec::with_capacity(4096);
    let mut chunk = [0u8; 1024];
    loop {
        let n = response.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > 48 * 1024 {
            break;
        }
    }
    Ok(body)
}

fn fetch_binance_crypto(symbol: &str, include_sparkline: bool) -> Result<AssetQuote> {
    let mut url = StackBuf::<96>::new();
    let _ = write!(
        url,
        "https://api.binance.com/api/v3/ticker/24hr?symbol={symbol}"
    );
    let body = http_get_raw(url.as_str())?;
    let parsed: BinanceTickerResp<'_> = serde_json::from_slice(&body)?;

    let price: f64 = parsed
        .last_price
        .parse()
        .map_err(|_| anyhow!("Invalid Binance lastPrice"))?;
    let change_pct: f32 = parsed.price_change_percent.parse().unwrap_or(0.0);
    let day_high: f64 = parsed.high_price.parse().unwrap_or(price);
    let day_low: f64 = parsed.low_price.parse().unwrap_or(price);
    let prev_close: f64 = parsed
        .prev_close_price
        .parse()
        .unwrap_or(price / (1.0 + (change_pct as f64 / 100.0)));

    let mut quote = AssetQuote {
        live: true,
        market_open: true, // Binance Spot markets trade 24/7
        price,
        prev_close,
        change_pct,
        day_high,
        day_low,
        ..Default::default()
    };

    if include_sparkline {
        let mut kline_url = StackBuf::<112>::new();
        let _ = write!(
            kline_url,
            "https://api.binance.com/api/v3/klines?symbol={symbol}&interval=15m&limit={SPARKLINE_POINTS}"
        );
        if let Ok(kline_body) = http_get_raw(kline_url.as_str()) {
            if let Ok(series) = serde_json::from_slice::<BinanceKlineSeries>(&kline_body) {
                for &pt in &series.points[..series.len] {
                    quote.push_history_point(pt);
                }
            }
        }
    }

    if quote.sparkline_len >= 2 {
        let last = (quote.sparkline_len as usize) - 1;
        quote.sparkline[last] = price as f32;
        quote.recompute_active_15m_windows();
    } else if quote.sparkline_len == 0 {
        quote.push_history_point(price as f32);
    }
    Ok(quote)
}

fn fetch_yahoo_chart(encoded_ticker: &str) -> Result<AssetQuote> {
    let mut url = StackBuf::<112>::new();
    let _ = write!(
        url,
        "https://query1.finance.yahoo.com/v8/finance/chart/{encoded_ticker}?interval=15m&range=1d"
    );
    let body = http_get_raw(url.as_str())?;
    let parsed: YahooChartResp = serde_json::from_slice(&body)?;

    let result = parsed
        .chart
        .result
        .and_then(|mut v| {
            if v.is_empty() {
                None
            } else {
                Some(v.swap_remove(0))
            }
        })
        .ok_or_else(|| anyhow!("Empty Yahoo chart result"))?;

    let meta = result.meta;
    let price = meta
        .regular_market_price
        .ok_or_else(|| anyhow!("Missing Yahoo regularMarketPrice"))?;
    let prev_close = meta
        .chart_previous_close
        .or(meta.previous_close)
        .unwrap_or(price);
    let day_high = meta.regular_market_day_high.unwrap_or(price);
    let day_low = meta.regular_market_day_low.unwrap_or(price);

    let change_pct = if prev_close > 1e-6 {
        (((price - prev_close) / prev_close) * 100.0) as f32
    } else {
        0.0
    };

    let mut quote = AssetQuote {
        live: true,
        market_open: false,
        price,
        prev_close,
        change_pct,
        day_high,
        day_low,
        ..Default::default()
    };

    // Collect timestamp-paired valid 15m candle closes
    let mut valid_ts = [0u64; SPARKLINE_POINTS];
    if let Some(series) = result.indicators.quote.first() {
        for (i, &opt_c) in series.close.iter().enumerate() {
            if let Some(c) = opt_c {
                let f = c as f32;
                if f > 0.0 && f.is_finite() {
                    let ts = result.timestamp.get(i).copied().unwrap_or(0);
                    let len = (quote.sparkline_len as usize).min(SPARKLINE_POINTS);
                    if len < SPARKLINE_POINTS {
                        quote.sparkline[len] = f;
                        valid_ts[len] = ts;
                        quote.sparkline_len = (len + 1) as u8;
                    } else {
                        quote.sparkline.copy_within(1..SPARKLINE_POINTS, 0);
                        valid_ts.copy_within(1..SPARKLINE_POINTS, 0);
                        quote.sparkline[SPARKLINE_POINTS - 1] = f;
                        valid_ts[SPARKLINE_POINTS - 1] = ts;
                    }
                }
            }
        }
    }

    let n = (quote.sparkline_len as usize).min(SPARKLINE_POINTS);
    let now_epoch = current_epoch_secs();
    let last_candle_ts = if n > 0 { valid_ts[n - 1] } else { 0 };
    let ref_ts = meta.regular_market_time.unwrap_or(last_candle_ts).max(last_candle_ts);

    // An exchange is considered actively trading if its latest candle/trade is within the last 30 minutes
    // (or if SNTP clock hasn't synced yet, i.e., now_epoch < 1_700_000_000, we check that regularMarketTime
    // matches the latest 15m candle within 30 minutes so stale contract rollovers like GC=F are rejected).
    let clock_synced = now_epoch > 1_700_000_000;
    let candle_is_fresh = last_candle_ts > 0
        && ref_ts.saturating_sub(last_candle_ts) <= 1800
        && (!clock_synced || now_epoch.saturating_sub(last_candle_ts) <= 1800);

    quote.market_open = candle_is_fresh;

    if candle_is_fresh && n >= 2 {
        quote.sparkline[n - 1] = price as f32;
        let cur = price as f32;

        // 15m delta: only compare against a candle whose timestamp is genuinely 8..35 minutes prior
        let dt_15 = last_candle_ts.saturating_sub(valid_ts[n - 2]);
        if (480..=2100).contains(&dt_15) && quote.sparkline[n - 2] > 1e-6 {
            quote.change_15m_pct = ((cur - quote.sparkline[n - 2]) / quote.sparkline[n - 2]) * 100.0;
        }

        // 1h delta: find the candle in the current session closest to 60 minutes (2400..5400s) prior
        for k in (0..n.saturating_sub(1)).rev() {
            let dt = last_candle_ts.saturating_sub(valid_ts[k]);
            if (2400..=5400).contains(&dt) && quote.sparkline[k] > 1e-6 {
                quote.change_1h_pct = ((cur - quote.sparkline[k]) / quote.sparkline[k]) * 100.0;
                break;
            }
        }
    } else if quote.sparkline_len == 0 {
        quote.push_history_point(price as f32);
    }

    Ok(quote)
}

static META_TEMPLATE_HANDSHAKE_SENT: AtomicBool = AtomicBool::new(false);

fn dispatch_remote_alert(spec: &AssetSpec, ev: &AnomalyEvent) -> Result<WhatsAppState> {
    let meta_token = env!("WHATSAPP_TOKEN").trim();
    let meta_phone_id = env!("WHATSAPP_PHONE_ID").trim();
    let meta_to_raw = env!("WHATSAPP_TO_PHONE").trim();

    let webhook_url = env!("ALERT_WEBHOOK_URL").trim();
    let cmb_phone = env!("ALERT_WHATSAPP_PHONE").trim().trim_start_matches('+');
    let cmb_key = env!("ALERT_WHATSAPP_APIKEY").trim();

    let mut sent_any = false;

    // 1. Official Meta (Facebook) WhatsApp Cloud API (`POST https://graph.facebook.com/v21.0/{PHONE_ID}/messages`)
    if !meta_token.is_empty() && !meta_phone_id.is_empty() && !meta_to_raw.is_empty() {
        let mut clean_to = StackBuf::<24>::new();
        for ch in meta_to_raw.chars().filter(|c| c.is_ascii_digit()) {
            let _ = clean_to.write_char(ch);
        }

        let mut url = StackBuf::<128>::new();
        let _ = write!(
            url,
            "https://graph.facebook.com/v21.0/{meta_phone_id}/messages"
        );

        let mut auth_hdr = StackBuf::<512>::new();
        let _ = write!(auth_hdr, "Bearer {meta_token}");

        // On the very first manual test ("1. WHATSAPP TEST AT"), also trigger `hello_world` template
        // if not yet sent so the WhatsApp thread opens on the user's phone even if the 24h window wasn't open.
        if ev.timeframe == AnomalyTimeframe::Test15m
            && !META_TEMPLATE_HANDSHAKE_SENT.swap(true, Ordering::Relaxed)
        {
            let mut tpl_body = StackBuf::<256>::new();
            let _ = write!(
                tpl_body,
                r#"{{"messaging_product":"whatsapp","to":"{}","type":"template","template":{{"name":"hello_world","language":{{"code":"en_US"}}}}}}"#,
                clean_to.as_str()
            );
            let _ = http_post_json(url.as_str(), Some(auth_hdr.as_str()), tpl_body.as_bytes());
        }

        let is_bull = ev.kind.is_bullish();
        let hdr_icon = if is_bull {
            "🟢 🚀 *ESP32 SPIKE ALARM*"
        } else {
            "🔴 🚨 *ESP32 CRASH ALARM*"
        };
        let c15_dot = if ev.change_15m_pct >= 0.0 { "🟢" } else { "🔴" };
        let c1h_dot = if ev.change_1h_pct >= 0.0 { "🟢" } else { "🔴" };
        let c24_dot = if ev.change_24h_pct >= 0.0 { "🟢" } else { "🔴" };

        let mut body = StackBuf::<768>::new();
        let _ = write!(
            body,
            r#"{{"messaging_product":"whatsapp","recipient_type":"individual","to":"{}","type":"text","text":{{"preview_url":false,"body":"{}\n━━━━━━━━━━━━━━\n📌 *Varlık:* *{}* (`{}`)\n⚠️ *Sinyal:* `{}` (`{}`)\n💰 *Canlı Fiyat:* `{}{:.2}`\n━━━━━━━━━━━━━━\n> {} *15 Dakika:* `{:+.2}%`\n> {} *1 Saatlik:* `{:+.2}%`\n> {} *24s Günlük:* `{:+.2}%`\n> ⚡ *Z-Score:* `{:+.2}σ`"}}}}"#,
            clean_to.as_str(),
            hdr_icon,
            spec.display_symbol,
            spec.group.label(),
            ev.kind.title(),
            ev.timeframe,
            spec.currency,
            ev.price,
            c15_dot,
            ev.change_15m_pct,
            c1h_dot,
            ev.change_1h_pct,
            c24_dot,
            ev.change_24h_pct,
            ev.zscore
        );

        log::info!(
            "Dispatching Meta WhatsApp Cloud API alert for {} ({})...",
            spec.display_symbol,
            ev.kind.title()
        );
        http_post_json(url.as_str(), Some(auth_hdr.as_str()), body.as_bytes())?;
        sent_any = true;
    }

    // 2. Optional CallMeBot Fallback (if configured)
    if !cmb_phone.is_empty() && !cmb_key.is_empty() {
        let mut url = StackBuf::<384>::new();
        let _ = write!(
            url,
            "https://api.callmebot.com/whatsapp.php?phone={cmb_phone}&apikey={cmb_key}&text=*ESP32+CRASH+ALARM*%0AVarlik:+*{}*%0ADurum:+{}+({})%0AFiyat:+{}{:.2}%0A15dk:+{:+.2}%25+%7C+1sa:+{:+.2}%25%0AZ:+{:+.2}s",
            spec.display_symbol,
            ev.kind.url_slug(),
            ev.timeframe,
            spec.currency,
            ev.price,
            ev.change_15m_pct,
            ev.change_1h_pct,
            ev.zscore
        );
        log::info!(
            "Dispatching CallMeBot WhatsApp alert for {}...",
            spec.display_symbol
        );
        let _ = http_get_raw(url.as_str())?;
        sent_any = true;
    }

    // 3. Optional Custom Webhook (if configured)
    if !webhook_url.is_empty() {
        let mut payload = StackBuf::<256>::new();
        let _ = write!(
            payload,
            r#"{{"symbol":"{}","favorite":{},"anomaly":"{}","timeframe":"{}","price":{:.4},"change_15m_pct":{:.2},"change_1h_pct":{:.2},"change_24h_pct":{:.2},"zscore":{:.2}}}"#,
            spec.display_symbol,
            spec.is_favorite,
            ev.kind.title(),
            ev.timeframe,
            ev.price,
            ev.change_15m_pct,
            ev.change_1h_pct,
            ev.change_24h_pct,
            ev.zscore
        );
        http_post_json(webhook_url, None, payload.as_bytes())?;
        sent_any = true;
    }

    if sent_any {
        Ok(WhatsAppState::SentOk)
    } else {
        Ok(WhatsAppState::MissingConfig)
    }
}

fn http_post_json(url: &str, auth_bearer: Option<&str>, payload: &[u8]) -> Result<()> {
    let http_cfg = HttpConfig {
        use_global_ca_store: true,
        crt_bundle_attach: Some(esp_idf_sys::esp_crt_bundle_attach),
        timeout: Some(core::time::Duration::from_secs(8)),
        buffer_size: Some(4096),
        buffer_size_tx: Some(2048),
        ..Default::default()
    };
    let conn = EspHttpConnection::new(&http_cfg)?;
    let mut client = HttpClient::wrap(conn);

    let mut resp_buf = [0u8; 512];
    let status = if let Some(auth) = auth_bearer {
        let headers = [
            ("Authorization", auth),
            ("Content-Type", "application/json"),
        ];
        let mut req = client.request(Method::Post, url, &headers)?;
        req.write(payload)?;
        let mut resp = req.submit()?;
        let st = resp.status();
        let n = resp.read(&mut resp_buf).unwrap_or(0);
        if !(200..300).contains(&st) {
            let err_txt = core::str::from_utf8(&resp_buf[..n]).unwrap_or("");
            log::warn!("HTTP POST failed ({}): {}", st, err_txt);
        }
        st
    } else {
        let headers = [("Content-Type", "application/json")];
        let mut req = client.request(Method::Post, url, &headers)?;
        req.write(payload)?;
        let resp = req.submit()?;
        resp.status()
    };

    if !(200..300).contains(&status) {
        return Err(anyhow!("HTTP POST status {}", status));
    }
    Ok(())
}
