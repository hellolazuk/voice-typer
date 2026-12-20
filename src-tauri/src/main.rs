#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Sample;
use serde::{Deserialize, Serialize};
use std::{
    io::Cursor,
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const GROQ_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const MODEL: &str = "whisper-large-v3-turbo";

/* ───────────── সেটিংস ───────────── */

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    #[serde(default)]
    api_key: String,
    #[serde(default = "d_lang")]
    language: String,
    #[serde(default = "d_shortcut")]
    shortcut: String,
    #[serde(default = "d_true")]
    restore_clipboard: bool,
}
fn d_lang() -> String { "bn".into() }
fn d_shortcut() -> String { "Alt+Shift+Space".into() }
fn d_true() -> bool { true }
impl Default for Settings {
    fn default() -> Self {
        Settings { api_key: String::new(), language: d_lang(), shortcut: d_shortcut(), restore_clipboard: true }
    }
}

fn settings_path(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("settings.json"))
}
fn load_settings(app: &AppHandle) -> Settings {
    settings_path(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}
fn store_settings(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let p = settings_path(app).ok_or("সেটিংস ফোল্ডার পাওয়া যায়নি")?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(p, json).map_err(|e| e.to_string())
}

/* ───────────── অ্যাপ স্টেট ───────────── */

#[derive(Default)]
struct AppState {
    recorder: Mutex<Option<Recorder>>,
    status: Mutex<String>,
}

fn set_status(app: &AppHandle, msg: &str) {
    *app.state::<AppState>().status.lock().unwrap() = msg.to_string();
}
fn set_title(app: &AppHandle, t: &str) {
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_title(if t.is_empty() { None } else { Some(t) });
    }
}
fn flash_error(app: &AppHandle) {
    set_title(app, "⚠️");
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        set_title(&a, "");
    });
}
fn show_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/* ───────────── মাইক রেকর্ডিং ───────────── */

struct Recorder {
    stop_tx: mpsc::Sender<()>,
    handle: std::thread::JoinHandle<Result<(Vec<f32>, u32), String>>,
}

fn build_stream<T>(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    buf: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let ch = cfg.channels as usize;
    device
        .build_input_stream(
            cfg,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut b = buf.lock().unwrap();
                for frame in data.chunks(ch) {
                    let mut sum = 0f32;
                    for &x in frame {
                        sum += f32::from_sample(x);
                    }
                    b.push(sum / ch as f32);
                }
            },
            |e| eprintln!("audio error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

impl Recorder {
    fn start() -> Result<Recorder, String> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let handle = std::thread::spawn(move || {
            let buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
            let setup = (|| -> Result<(cpal::Stream, u32), String> {
                let host = cpal::default_host();
                let dev = host.default_input_device().ok_or("মাইক পাওয়া যায়নি")?;
                let sup = dev.default_input_config().map_err(|e| e.to_string())?;
                let rate = sup.sample_rate().0;
                let cfg: cpal::StreamConfig = sup.config();
                let stream = match sup.sample_format() {
                    cpal::SampleFormat::F32 => build_stream::<f32>(&dev, &cfg, buf.clone())?,
                    cpal::SampleFormat::I16 => build_stream::<i16>(&dev, &cfg, buf.clone())?,
                    cpal::SampleFormat::U16 => build_stream::<u16>(&dev, &cfg, buf.clone())?,
                    other => return Err(format!("অসমর্থিত অডিও ফরম্যাট: {other:?}")),
                };
                stream.play().map_err(|e| e.to_string())?;
                Ok((stream, rate))
            })();
            match setup {
                Err(e) => {
                    let _ = ready_tx.send(Err(e.clone()));
                    Err(e)
                }
                Ok((stream, rate)) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = stop_rx.recv();
                    drop(stream);
                    let data = std::mem::take(&mut *buf.lock().unwrap());
                    Ok((data, rate))
                }
            }
        });
        ready_rx.recv().map_err(|e| e.to_string())??;
        Ok(Recorder { stop_tx, handle })
    }

    fn stop(self) -> Result<(Vec<f32>, u32), String> {
        let _ = self.stop_tx.send(());
        self.handle.join().map_err(|_| "রেকর্ডিং থ্রেড ব্যর্থ".to_string())?
    }
}

/* ───────────── অডিও প্রসেসিং ───────────── */

fn to_16k(input: &[f32], rate: u32) -> Vec<f32> {
    if rate == 16000 {
        return input.to_vec();
    }
    let ratio = rate as f64 / 16000.0;
    let n = (input.len() as f64 / ratio) as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let start = (i as f64 * ratio) as usize;
        if start >= input.len() {
            break;
        }
        let end = (((i + 1) as f64 * ratio) as usize).min(input.len()).max(start + 1);
        let sum: f32 = input[start..end].iter().sum();
        out.push(sum / (end - start) as f32);
    }
    out
}

fn encode_wav(samples: &[f32]) -> Result<Vec<u8>, String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cur = Cursor::new(Vec::new());
    {
        let mut w = hound::WavWriter::new(&mut cur, spec).map_err(|e| e.to_string())?;
        for &s in samples {
            w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .map_err(|e| e.to_string())?;
        }
        w.finalize().map_err(|e| e.to_string())?;
    }
    Ok(cur.into_inner())
}

/* ───────────── Groq Whisper ───────────── */

async fn transcribe(s: &Settings, wav: Vec<u8>) -> Result<String, String> {
    let part = reqwest::multipart::Part::bytes(wav)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| e.to_string())?;
    let mut form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", MODEL)
        .text("response_format", "json")
        .text("temperature", "0");
    if s.language != "auto" {
        form = form.text("language", s.language.clone());
    }
    let resp = reqwest::Client::new()
        .post(GROQ_URL)
        .bearer_auth(s.api_key.trim())
        .multipart(form)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("ইন্টারনেট/সার্ভার সমস্যা: {e}"))?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let short: String = body.chars().take(200).collect();
        return Err(format!("Groq ত্রুটি {status}: {short}"));
    }
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    Ok(v["text"].as_str().unwrap_or("").trim().to_string())
}

/* ───────────── ভয়েস কমান্ড (দাঁড়ি, কমা…) ───────────── */

fn apply_commands(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let strip = |w: &str| w.trim_matches(|c: char| "।,.?!;:".contains(c)).to_string();
    let mut out = String::new();
    let mut i = 0;
    while i < words.len() {
        let w = strip(words[i]);
        let next = words.get(i + 1).map(|n| strip(n));
        let (rep, skip): (Option<&str>, usize) = match w.as_str() {
            "দাঁড়ি" | "দাড়ি" => (Some("।"), 1),
            "কমা" => (Some(","), 1),
            "প্রশ্নবোধক" => {
                if next.as_deref() == Some("চিহ্ন") { (Some("?"), 2) } else { (Some("?"), 1) }
            }
            "নতুন" | "নিউ" if next.as_deref() == Some("লাইন") => (Some("\n"), 2),
            _ => (None, 1),
        };
        match rep {
            Some("\n") => out.push('\n'),
            Some(p) => {
                out.push_str(p);
                out.push(' ');
            }
            None => {
                if !out.is_empty() && !out.ends_with(|c| c == ' ' || c == '\n') {
                    out.push(' ');
                }
                out.push_str(words[i]);
            }
        }
        i += skip;
    }
    out.trim_end().to_string()
}

/* ───────────── লেখা বসানো (ক্লিপবোর্ড + Cmd+V) ───────────── */

fn paste_text(text: &str, restore: bool) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let old = if restore { cb.get_text().ok() } else { None };
    cb.set_text(text.to_string()).map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(80));
    press_paste()?;
    if let Some(o) = old {
        std::thread::sleep(Duration::from_millis(500));
        let _ = cb.set_text(o);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn press_paste() -> Result<(), String> {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    const KEY_V: u16 = 9;
    for down in [true, false] {
        let src = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| "কিবোর্ড ইভেন্ট সোর্স তৈরি হয়নি".to_string())?;
        let ev = CGEvent::new_keyboard_event(src, KEY_V, down)
            .map_err(|_| "কিবোর্ড ইভেন্ট তৈরি হয়নি".to_string())?;
        ev.set_flags(CGEventFlags::CGEventFlagCommand);
        ev.post(CGEventTapLocation::HID);
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
#[cfg(not(target_os = "macos"))]
fn press_paste() -> Result<(), String> {
    Err("এই সংস্করণ শুধু macOS-এর জন্য".into())
}

#[cfg(target_os = "macos")]
fn ensure_accessibility() -> bool {
    use core_foundation::{base::TCFType, boolean::CFBoolean, dictionary::CFDictionary, string::CFString};
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(opts: core_foundation::dictionary::CFDictionaryRef) -> bool;
    }
    let key = CFString::new("AXTrustedCheckOptionPrompt");
    let dict = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef()) }
}
#[cfg(not(target_os = "macos"))]
fn ensure_accessibility() -> bool {
    true
}

/* ───────────── মূল ফ্লো ───────────── */

async fn transcribe_and_type(app: &AppHandle, rec: Recorder) -> Result<String, String> {
    let s = load_settings(app);
    let (samples, rate) = tauri::async_runtime::spawn_blocking(move || rec.stop())
        .await
        .map_err(|e| e.to_string())??;
    if samples.len() < (rate as usize) / 3 {
        return Ok("খুব ছোট রেকর্ডিং, বাদ দেওয়া হয়েছে".into());
    }
    let peak = samples.iter().fold(0f32, |m, x| m.max(x.abs()));
    if peak < 0.01 {
        return Err("কোনো শব্দ পাওয়া যায়নি। মাইক পারমিশন ও ভলিউম দেখুন".into());
    }
    let wav = encode_wav(&to_16k(&samples, rate))?;
    let text = apply_commands(&transcribe(&s, wav).await?);
    if text.trim().is_empty() {
        return Ok("কিছু বোঝা যায়নি".into());
    }
    let (t2, restore) = (text.clone(), s.restore_clipboard);
    tauri::async_runtime::spawn_blocking(move || paste_text(&t2, restore))
        .await
        .map_err(|e| e.to_string())??;
    Ok(format!("লেখা হয়েছে: {text}"))
}

async fn finish(app: AppHandle, rec: Recorder) {
    match transcribe_and_type(&app, rec).await {
        Ok(msg) => {
            set_status(&app, &msg);
            set_title(&app, "");
        }
        Err(e) => {
            set_status(&app, &format!("ত্রুটি: {e}"));
            flash_error(&app);
        }
    }
}

fn toggle(app: &AppHandle) {
    let state = app.state::<AppState>();
    let existing = state.recorder.lock().unwrap().take();
    if let Some(rec) = existing {
        set_title(app, "⏳");
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            finish(app2, rec).await;
        });
        return;
    }
    if load_settings(app).api_key.trim().is_empty() {
        set_status(app, "আগে সেটিংসে Groq API key দিন");
        show_settings(app);
        return;
    }
    match Recorder::start() {
        Ok(r) => {
            *state.recorder.lock().unwrap() = Some(r);
            set_title(app, "🔴");
            set_status(app, "শুনছি…");
        }
        Err(e) => {
            set_status(app, &format!("মাইক চালু হয়নি: {e}"));
            flash_error(app);
        }
    }
}

fn register_shortcut(app: &AppHandle, accel: &str) -> Result<(), String> {
    let sc: Shortcut = accel
        .parse()
        .map_err(|e| format!("শর্টকাট ঠিক নয় ({accel}): {e:?}"))?;
    let gs = app.global_shortcut();
    gs.unregister_all().map_err(|e| e.to_string())?;
    gs.on_shortcut(sc, |app, _sc, ev| {
        if ev.state() == ShortcutState::Pressed {
            toggle(app);
        }
    })
    .map_err(|e| e.to_string())
}

/* ───────────── কমান্ড (সেটিংস পেজ থেকে) ───────────── */

#[tauri::command]
fn get_settings(app: AppHandle) -> Settings {
    load_settings(&app)
}
#[tauri::command]
fn save_settings(app: AppHandle, settings: Settings) -> Result<(), String> {
    register_shortcut(&app, &settings.shortcut)?;
    store_settings(&app, &settings)
}
#[tauri::command]
fn get_status(state: tauri::State<AppState>) -> String {
    state.status.lock().unwrap().clone()
}
#[tauri::command]
fn check_accessibility() -> bool {
    ensure_accessibility()
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            get_status,
            check_accessibility
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let handle = app.handle().clone();
            let open = MenuItem::with_id(app, "open", "সেটিংস…", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "বের হন", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main").menu(&menu);
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.on_menu_event(|app, event| match event.id.as_ref() {
                "open" => show_settings(app),
                "quit" => app.exit(0),
                _ => {}
            })
            .build(app)?;
            set_title(&handle, "🎙");

            let s = load_settings(&handle);
            if let Err(e) = register_shortcut(&handle, &s.shortcut) {
                set_status(&handle, &e);
                show_settings(&handle);
            }
            if s.api_key.trim().is_empty() {
                show_settings(&handle);
            }
            let _ = ensure_accessibility();
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("অ্যাপ চালু করা যায়নি");
}
