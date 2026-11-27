# esp32-rust-market-watch
### CrowPanel 1.28" ESP32-S3 — Zero-Copy Embedded Rust Real-Time Market & WhatsApp Anomaly Watch OS

<p align="center">
  <img src="assets/watch_hero_nvda.jpg" width="31%" alt="ESP32-S3 Rotary Watch NVDA Live Card" />
  <img src="assets/watch_gold_bull.jpg" width="31%" alt="ESP32-S3 Rotary Watch GOLD Bullish Breakout" />
  <img src="assets/watch_main_menu.jpg" width="31%" alt="ESP32-S3 Rotary Watch Main Menu" />
</p>

USB üzerinden beslenen **Elecrow CrowPanel 1.28" Round Rotary Display (`ESP32-S3R8`, Dual-Core 240MHz, 16MB Quad Flash, 8MB Octal PSRAM, 240×240 GC9A01 IPS, CST816D Kapasitif Dokunmatik + Döner Metal Kadran)** üzerinde sıfırdan **Embedded Rust (`ESP-IDF v5.2.2 + FreeRTOS + embedded-graphics`)** ile geliştirdiğim gerçek zamanlı borsa, kripto, döviz, emtia takip ve **Meta WhatsApp Cloud API** anomali uyarı sistemi.

---

## Canlı Donanım & WhatsApp Alarm Vitrini

### 1. Yuvarlak Kadran UI & Anomali Bildirimleri (`240×240 GC9A01 IPS`)

| Ana Menü (4 Mod) | Yükseliş Ekranı (`GOLD 24S: +4.01%`) | Düşüş & Üst Anomali Rozeti (`NVDA` / `AMZN`) |
| :---: | :---: | :---: |
| <img src="assets/watch_main_menu.jpg" width="250" /> | <img src="assets/watch_gold_bull.jpg" width="250" /> | <img src="assets/watch_nvda_toast.jpg" width="250" /> |
| Döner bezel veya dokunmatik ile 4 mod arasında geçiş | Günlük (`24S`) değişime göre tam yeşil tema & 32-mum sparkline | Aktif ekranı bölmeden üstte beliren `! GOLD 15d:+2.4% !` anomali rozeti |

### 2. Gerçek Zamanlı Meta WhatsApp Cloud API Bildirimleri

Favori varlıklarda (`NVDA`, `TSLA`, `GOLD`, `AMZN`, `META`) **15 dakikalık (`15m`)** veya **1 saatlik (`1h`)** eşik kırılımı yakalandığında ESP32-S3 doğrudan `graph.facebook.com/v21.0` üzerinden telefona renkli durum kartı gönderir:

<p align="center">
  <img src="assets/whatsapp_portfolio_summary.png" width="42%" alt="WhatsApp Live Portfolio Summary" />
  &nbsp;&nbsp;&nbsp;
  <img src="assets/whatsapp_bull_bear_alerts.png" width="42%" alt="WhatsApp Bull and Bear Alerts" />
</p>

---

## Teknik Mimari (Idiomatic Zero-Copy Embedded Rust)

- **Sıfır-Kopya (`Zero-Copy`) Veri ve Bellek Modeli**:
  - [`portfolio.json`](./portfolio.json) derleme anında `.rodata` Flash ROM segmentine gömülür ve `#[serde(borrow)]` ile doğrudan `&'static str` dilimleri olarak sıfır heap kopyasıyla okunur.
  - Çalışma zamanında `std::string::String`, `heapless::String` veya dinamik `serde_json::Value` DOM ağacı kullanılmaz.
  - Tüm URL, HTTP başlığı ve ekran metinleri sabit boyutlu stack tamponu (`StackBuf<N>`) üzerinde formatlanır; Binance 15m mum dizileri özel `serde::de::Visitor` (`SeqAccess`) ile doğrudan `[f32; 32]` stack dizisine akıtılır.
- **Lock-Free PSRAM Double-Buffering (`60 FPS`)**:
  - `240×240` RGB565 (`115,200` byte) arka tampon 8MB Octal PSRAM üzerinde tutulur.
  - Render döngüsü `Mutex` altında yalnızca `Copy` semantiğine sahip hafif bir `UiSnapshot` kopyası alır ve tüm grafik çizimini kilitsiz (`lock-free`) tamamlayıp 40MHz SPI2 DMA ile ekrana basar.
- **Gerçek 15 Dakikalık (`15m`) ve 1 Saatlik (`1h`) Mum Takibi**:
  - Yahoo Finance v8 (`interval=15m&range=1d`) ve Binance Spot (`interval=15m`) verileriyle her varlık için gerçek 15 dakikalık mum kapanışları tutulur.
  - 15 dakikalık periyot içindeki anlık fiyat değişimleri aktif mumu yerinde (`in-place`) günceller; yeni mum yalnızca `900 sn` sınırında açılır. Böylece `15dk` ve `1sa` ($4 \times 15\text{dk}$) yüzdeleri her zaman gerçek mum kapanışlarını yansıtır.

---

## Donanım Pin Haritası (`ESP32 Display-1.28-V1.0.sch`)

| Donanım Birimi | GPIO Pinleri | Açıklama |
| :--- | :--- | :--- |
| **LCD & Dokunmatik 3.3V Güç Kapısı** | `GPIO 1` | Ekran başlatılmadan önce `HIGH` sürülmelidir |
| **Harici 5V Güç Kapısı** | `GPIO 2` | Harici çevre birimleri için `HIGH` |
| **GC9A01 SPI2 IPS Ekran** | `SCLK=10`, `MOSI=11`, `CS=9`, `DC=3`, `RST=14`, `BL=46` | 240×240 RGB565, 40MHz DMA |
| **CST816D Kapasitif Dokunmatik** | `SDA=6`, `SCL=7`, `INT=5`, `RST=13` | I2C1 @ `400kHz`, Adres `0x15` |
| **Döner Enkoder & Mekanik Buton** | `ENC_A=45`, `ENC_B=42`, `SW=41` | 1000Hz 4-geçişli tam tık (`detent`) çözücü |
| **Durum LED'i & PWM Çıkışı** | `LED=40`, `PWM=4` | `GPIO 33..37` dahili Octal PSRAM hattıdır, dokunulmaz |

---

## Kurulum ve Çalıştırma

1. Örnek ortam dosyasını kopyalayıp kendi Wi-Fi ve Meta WhatsApp Cloud API bilgilerinizi girin:
   ```bash
   cp .env.example .env
   ```
   ```dotenv
   WIFI_SSID="WIFI_ADINIZ"
   WIFI_PASS="WIFI_SIFRENIZ"

   WHATSAPP_TOKEN="EAAG..."
   WHATSAPP_PHONE_ID="123456789012345"
   WHATSAPP_TO_PHONE="905XXXXXXXXX"
   ```

2. ESP32-S3 Xtensa Rust toolchain ile derleyip saate yükleyin:
   ```bash
   source "$HOME/export-esp.sh"
   cargo clippy --release -- -D warnings
   cargo build --release
   espflash flash --port /dev/cu.usbmodem21101 --flash-size 16mb \
     --partition-table partitions.csv \
     --bootloader target/xtensa-esp32s3-espidf/release/bootloader.bin \
     target/xtensa-esp32s3-espidf/release/stock-monitor-esp32
   ```

3. *(Opsiyonel)* Mac üzerinde USB-Serial ses sentezleyici köprüsünü çalıştırın:
   ```bash
   python3 scripts/host_audio_daemon.py /dev/cu.usbmodem21101
   ```
