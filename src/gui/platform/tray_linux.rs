use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};

use ksni::TrayMethods;

use crate::config::SelectionMode;
use crate::gui::platform::TrayCallbacks;

pub(crate) struct LinuxTrayHandle {
    rt_handle: tokio::runtime::Handle,
    inner: Arc<Mutex<Option<ksni::Handle<YanxiTray>>>>,
    pending_tooltip: Arc<Mutex<Option<String>>>,
    pending_mode: Arc<Mutex<SelectionMode>>,
}

impl Drop for LinuxTrayHandle {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(handle) = guard.take() {
                self.rt_handle.spawn(async move {
                    handle.shutdown().await;
                });
            }
        }
    }
}

struct YanxiTray {
    mode: SelectionMode,
    tooltip: String,
    callbacks: TrayCallbacks,
}

fn mode_to_index(mode: SelectionMode) -> usize {
    match mode {
        SelectionMode::Companion => 0,
        SelectionMode::Automatic => 1,
        SelectionMode::Manual => 2,
    }
}

fn index_to_mode(index: usize) -> SelectionMode {
    match index {
        1 => SelectionMode::Automatic,
        2 => SelectionMode::Manual,
        _ => SelectionMode::Companion,
    }
}

pub(crate) fn decode_icon_argb32(png_bytes: &[u8]) -> Option<ksni::Icon> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let buf_len = reader.output_buffer_size()?;
    let mut raw = vec![0u8; buf_len];
    let info = reader.next_frame(&mut raw).ok()?;
    let frame = &raw[..info.buffer_size()];
    let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;

    let data = match info.color_type {
        png::ColorType::Rgba if frame.len() >= pixel_count * 4 => {
            let mut argb = frame[..pixel_count * 4].to_vec();
            for px in argb.chunks_exact_mut(4) {
                px.rotate_right(1); // [R, G, B, A] -> [A, R, G, B] (network byte order)
            }
            argb
        }
        png::ColorType::Rgb if frame.len() >= pixel_count * 3 => {
            let mut argb = Vec::with_capacity(pixel_count * 4);
            for px in frame[..pixel_count * 3].chunks_exact(3) {
                argb.extend_from_slice(&[255, px[0], px[1], px[2]]);
            }
            argb
        }
        _ => return None,
    };

    Some(ksni::Icon {
        width: info.width as i32,
        height: info.height as i32,
        data,
    })
}

fn cached_tray_icons() -> Vec<ksni::Icon> {
    static ICONS: OnceLock<Vec<ksni::Icon>> = OnceLock::new();
    ICONS
        .get_or_init(|| {
            decode_icon_argb32(include_bytes!("../../../assets/icon.png"))
                .into_iter()
                .collect()
        })
        .clone()
}

impl ksni::Tray for YanxiTray {
    fn id(&self) -> String {
        "yanxi-trans-r".into()
    }

    fn title(&self) -> String {
        "言蹊翻译".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        cached_tray_icons()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: String::new(),
            icon_pixmap: cached_tray_icons(),
            title: "言蹊翻译".into(),
            description: self.tooltip.clone(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.callbacks.on_toggle)();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: "显示 / 隐藏悬浮窗".into(),
                activate: Box::new(|this: &mut Self| (this.callbacks.on_toggle)()),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            SubMenu {
                label: "选词模式".into(),
                submenu: vec![
                    RadioGroup {
                        selected: mode_to_index(self.mode),
                        select: Box::new(|this: &mut Self, current| {
                            let next = index_to_mode(current);
                            this.mode = next;
                            (this.callbacks.on_set_mode)(next);
                        }),
                        options: vec![
                            RadioItem {
                                label: "按需划词".into(),
                                ..Default::default()
                            },
                            RadioItem {
                                label: "划选即译".into(),
                                ..Default::default()
                            },
                            RadioItem {
                                label: "手动模式".into(),
                                ..Default::default()
                            },
                        ],
                    }
                    .into(),
                ],
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "翻译历史".into(),
                activate: Box::new(|this: &mut Self| (this.callbacks.on_history)()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "设置".into(),
                activate: Box::new(|this: &mut Self| (this.callbacks.on_settings)()),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出".into(),
                activate: Box::new(|this: &mut Self| (this.callbacks.on_exit)()),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub(crate) fn start_tray_icon(
    rt_handle: &tokio::runtime::Handle,
    initial_mode: SelectionMode,
    initial_tooltip: &str,
    callbacks: TrayCallbacks,
) -> Option<LinuxTrayHandle> {
    let inner = Arc::new(Mutex::new(None));
    let pending_tooltip = Arc::new(Mutex::new(Some(initial_tooltip.to_owned())));
    let pending_mode = Arc::new(Mutex::new(initial_mode));

    let tray = YanxiTray {
        mode: initial_mode,
        tooltip: initial_tooltip.to_owned(),
        callbacks,
    };

    let inner_spawn = Arc::clone(&inner);
    let tip_spawn = Arc::clone(&pending_tooltip);
    let mode_spawn = Arc::clone(&pending_mode);
    rt_handle.spawn(async move {
        match tray.spawn().await {
            Ok(handle) => {
                let latest_tip = tip_spawn.lock().ok().and_then(|g| g.clone());
                let latest_mode = mode_spawn.lock().ok().map(|g| *g);
                if let Ok(mut guard) = inner_spawn.lock() {
                    *guard = Some(handle.clone());
                }
                if latest_tip.is_some() || latest_mode.is_some() {
                    let _ = handle
                        .update(move |tray: &mut YanxiTray| {
                            if let Some(tip) = latest_tip {
                                tray.tooltip = tip;
                            }
                            if let Some(mode) = latest_mode {
                                tray.mode = mode;
                            }
                        })
                        .await;
                }
            }
            Err(e) => {
                eprintln!(
                    "[Yanxi Tray] Linux SNI 系统托盘未启用（可能缺少 D-Bus 或 StatusNotifierWatcher）：{e}"
                );
            }
        }
    });

    Some(LinuxTrayHandle {
        rt_handle: rt_handle.clone(),
        inner,
        pending_tooltip,
        pending_mode,
    })
}

pub(crate) fn update_tooltip(handle: &LinuxTrayHandle, tip: &str) {
    if let Ok(mut guard) = handle.pending_tooltip.lock() {
        *guard = Some(tip.to_owned());
    }
    let ksni_handle = handle.inner.lock().ok().and_then(|g| g.clone());
    if let Some(ksni_handle) = ksni_handle {
        let tip_owned = tip.to_owned();
        handle.rt_handle.spawn(async move {
            let _ = ksni_handle
                .update(move |tray: &mut YanxiTray| {
                    tray.tooltip = tip_owned;
                })
                .await;
        });
    }
}

pub(crate) fn update_mode(handle: &LinuxTrayHandle, mode: SelectionMode) {
    if let Ok(mut guard) = handle.pending_mode.lock() {
        *guard = mode;
    }
    let ksni_handle = handle.inner.lock().ok().and_then(|g| g.clone());
    if let Some(ksni_handle) = ksni_handle {
        handle.rt_handle.spawn(async move {
            let _ = ksni_handle
                .update(move |tray: &mut YanxiTray| {
                    tray.mode = mode;
                })
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_decodes_to_256x256_argb32() {
        let icon = decode_icon_argb32(include_bytes!("../../../assets/icon.png"))
            .expect("embedded icon.png should decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.data.len(), 256 * 256 * 4);
    }

    #[test]
    fn rgba_to_argb32_reorders_channels_correctly() {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            // Pixel 0: R=10, G=20, B=30, A=40 -> ARGB32 [40, 10, 20, 30]
            // Pixel 1: R=100, G=150, B=200, A=255 -> ARGB32 [255, 100, 150, 200]
            writer
                .write_image_data(&[10, 20, 30, 40, 100, 150, 200, 255])
                .unwrap();
        }
        let icon = decode_icon_argb32(&png_bytes).expect("synthetic rgba png should decode");
        assert_eq!((icon.width, icon.height), (2, 1));
        assert_eq!(icon.data, vec![40, 10, 20, 30, 255, 100, 150, 200]);
    }
}
