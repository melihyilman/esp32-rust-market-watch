use std::collections::HashSet;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=.env");
    println!("cargo:rerun-if-changed=portfolio.json");
    println!("cargo:rerun-if-changed=sdkconfig.defaults");

    let mut provided_keys = HashSet::new();
    let env_path = Path::new(".env");

    if env_path.exists() {
        if let Ok(iter) = dotenvy::from_path_iter(env_path) {
            for (key, val) in iter.flatten() {
                println!("cargo:rustc-env={key}={val}");
                provided_keys.insert(key);
            }
        }
    }

    let defaults = [
        ("WIFI_SSID", ""),
        ("WIFI_PASS", ""),
        ("POLL_INTERVAL_SECS", "10"),
        ("ANOMALY_ZSCORE_THRESHOLD", "3.0"),
        ("ANOMALY_FLASH_PCT_STOCK", "1.8"),
        ("ANOMALY_1H_PCT_STOCK", "3.2"),
        ("ANOMALY_FLASH_PCT_CRYPTO", "2.2"),
        ("ANOMALY_1H_PCT_CRYPTO", "3.8"),
        ("ANOMALY_FLASH_PCT_FOREX", "0.8"),
        ("ANOMALY_1H_PCT_FOREX", "1.4"),
        ("ANOMALY_FLASH_PCT_VIX", "4.0"),
        ("AUDIO_ENABLED", "true"),
        ("WHATSAPP_TOKEN", ""),
        ("WHATSAPP_PHONE_ID", ""),
        ("WHATSAPP_TO_PHONE", ""),
        ("ALERT_WEBHOOK_URL", ""),
        ("ALERT_WHATSAPP_PHONE", ""),
        ("ALERT_WHATSAPP_APIKEY", ""),
    ];

    for (key, default_val) in defaults {
        if !provided_keys.contains(key) {
            let val = std::env::var(key).unwrap_or_else(|_| default_val.to_owned());
            println!("cargo:rustc-env={key}={val}");
        }
    }

    embuild::espidf::sysenv::output();
}
