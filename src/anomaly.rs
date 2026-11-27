//! # 15-Minute & 1-Hour Real-Time Financial Anomaly DSP Engine (`src/anomaly.rs`)
//!
//! Evaluates true 15-minute (`15m`) and 1-hour (`1h` = 4×15m candles) percentage moves
//! and rolling $3\sigma$ Z-score breakouts exclusively on the user's Favorites.

use crate::portfolio::{
    total_assets, AnomalyEvent, AnomalyKind, AnomalyTimeframe, AssetQuote, AssetSpec, MarketGroup,
    SPARKLINE_POINTS,
};

pub struct AnomalyConfig {
    pub zscore_threshold: f32,
    pub flash_15m_stock: f32,
    pub flash_1h_stock: f32,
    pub flash_15m_crypto: f32,
    pub flash_1h_crypto: f32,
    pub flash_15m_forex: f32,
    pub flash_1h_forex: f32,
    pub flash_15m_vix: f32,
    pub cooldown_secs: u64,
}

impl AnomalyConfig {
    pub fn from_env() -> Self {
        Self {
            zscore_threshold: env!("ANOMALY_ZSCORE_THRESHOLD").parse().unwrap_or(3.0),
            flash_15m_stock: env!("ANOMALY_FLASH_PCT_STOCK").parse().unwrap_or(1.8),
            flash_1h_stock: env!("ANOMALY_1H_PCT_STOCK").parse().unwrap_or(3.2),
            flash_15m_crypto: env!("ANOMALY_FLASH_PCT_CRYPTO").parse().unwrap_or(2.2),
            flash_1h_crypto: env!("ANOMALY_1H_PCT_CRYPTO").parse().unwrap_or(3.8),
            flash_15m_forex: env!("ANOMALY_FLASH_PCT_FOREX").parse().unwrap_or(0.8),
            flash_1h_forex: env!("ANOMALY_1H_PCT_FOREX").parse().unwrap_or(1.4),
            flash_15m_vix: env!("ANOMALY_FLASH_PCT_VIX").parse().unwrap_or(4.0),
            cooldown_secs: 900, // 15-minute cooldown per favorite asset unless move extends by >= 1.2%
        }
    }

    pub fn threshold_15m_for(&self, spec: &AssetSpec) -> f32 {
        if spec.is_volatility_index {
            self.flash_15m_vix
        } else {
            match spec.group {
                MarketGroup::Crypto => self.flash_15m_crypto,
                MarketGroup::Forex | MarketGroup::Commodities => self.flash_15m_forex,
                MarketGroup::Indices => 1.0,
                MarketGroup::Otc => self.flash_15m_stock * 1.5,
                _ => self.flash_15m_stock,
            }
        }
    }

    pub fn threshold_1h_for(&self, spec: &AssetSpec) -> f32 {
        if spec.is_volatility_index {
            self.flash_15m_vix * 1.5
        } else {
            match spec.group {
                MarketGroup::Crypto => self.flash_1h_crypto,
                MarketGroup::Forex | MarketGroup::Commodities => self.flash_1h_forex,
                MarketGroup::Indices => 1.8,
                MarketGroup::Otc => self.flash_1h_stock * 1.5,
                _ => self.flash_1h_stock,
            }
        }
    }
}

pub struct AnomalyEngine {
    pub config: AnomalyConfig,
    last_alert_epoch: std::vec::Vec<u64>,
    last_alert_price: std::vec::Vec<f64>,
}

impl Default for AnomalyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AnomalyEngine {
    pub fn new() -> Self {
        let count = total_assets();
        Self {
            config: AnomalyConfig::from_env(),
            last_alert_epoch: std::vec![0; count],
            last_alert_price: std::vec![0.0; count],
        }
    }

    pub fn evaluate(
        &mut self,
        spec: &AssetSpec,
        quote: &mut AssetQuote,
        now_epoch: u64,
    ) -> Option<AnomalyEvent> {
        let n = (quote.sparkline_len as usize).min(SPARKLINE_POINTS);
        if !quote.live || !quote.market_open || quote.price <= 0.0 || n < 5 {
            return None;
        }

        let current = quote.price as f32;
        quote.velocity_pct = quote.change_15m_pct;

        let pts = quote.sparkline_slice();
        let sum: f32 = pts.iter().copied().sum();
        let mean = sum / (n as f32);
        let variance: f32 = pts
            .iter()
            .map(|&x| {
                let d = x - mean;
                d * d
            })
            .sum::<f32>()
            / (n as f32);
        let stddev = variance.sqrt();

        // Floor sigma at 0.35% of mean so flat consolidations never produce artificial Z-score spikes
        let min_sigma = (mean * 0.0035).max(1e-4);
        let zscore = if stddev >= min_sigma {
            (current - mean) / stddev
        } else {
            0.0
        };
        quote.rolling_zscore = zscore;

        // STRICT RULE: Only Favorites can trigger an alarm & WhatsApp notification
        if !spec.is_favorite {
            return None;
        }

        let idx = spec.index;
        let elapsed = now_epoch.saturating_sub(self.last_alert_epoch[idx]);
        if self.last_alert_epoch[idx] > 0 && elapsed < self.config.cooldown_secs {
            let prev_alert_p = self.last_alert_price[idx];
            if prev_alert_p <= 0.0
                || ((quote.price - prev_alert_p).abs() / prev_alert_p) * 100.0 < 1.2
            {
                return None;
            }
        }

        let thresh_15m = self.config.threshold_15m_for(spec);
        let thresh_1h = self.config.threshold_1h_for(spec);
        let c15 = quote.change_15m_pct;
        let c1h = quote.change_1h_pct;

        let detected = if c15 <= -thresh_15m {
            Some((AnomalyKind::FlashCrash, AnomalyTimeframe::Min15))
        } else if c1h <= -thresh_1h {
            Some((AnomalyKind::FlashCrash, AnomalyTimeframe::Hour1))
        } else if spec.is_volatility_index && (c15 >= thresh_15m || c1h >= thresh_1h) {
            Some((AnomalyKind::VixFearSurge, AnomalyTimeframe::Min15))
        } else if c15 >= thresh_15m {
            Some((AnomalyKind::FlashSpike, AnomalyTimeframe::Min15))
        } else if c1h >= thresh_1h {
            Some((AnomalyKind::FlashSpike, AnomalyTimeframe::Hour1))
        } else if zscore.abs() >= self.config.zscore_threshold
            && c15.abs() >= (thresh_15m * 0.75)
            && n >= (SPARKLINE_POINTS / 2)
        {
            let kind = if zscore < 0.0 {
                AnomalyKind::FlashCrash
            } else {
                AnomalyKind::VolatilityBreakout
            };
            Some((kind, AnomalyTimeframe::ZScore15m))
        } else {
            None
        };

        let (kind, timeframe) = detected?;
        self.last_alert_epoch[idx] = now_epoch;
        self.last_alert_price[idx] = quote.price;
        quote.anomaly_count = quote.anomaly_count.saturating_add(1);

        Some(AnomalyEvent {
            asset_index: idx,
            kind,
            timeframe,
            price: quote.price,
            change_15m_pct: quote.change_15m_pct,
            change_1h_pct: quote.change_1h_pct,
            change_24h_pct: quote.change_pct,
            zscore,
            timestamp_epoch: now_epoch,
            acknowledged: false,
        })
    }
}
