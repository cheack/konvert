use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwAccel {
    Nvenc,
    Vaapi,
    #[default]
    None,
}

static DETECTED_HWACCEL: std::sync::OnceLock<HwAccel> = std::sync::OnceLock::new();
static DETECTED_NVENC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static DETECTED_VAAPI_NODE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
static DETECTED_VP9_VAAPI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static DETECTED_AV1_NVENC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static DETECTED_AV1_VAAPI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn probe_nvenc_encoder(encoder: &str) -> bool {
    let has_nvidia = Path::new("/dev/nvidia0").exists()
        || Path::new("/dev/nvidiactl").exists()
        || Path::new("/dev/nvhost-ctrl").exists();
    if !has_nvidia {
        return false;
    }
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-c:v",
            encoder,
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    matches!(status, Ok(s) if s.success())
}

fn collect_dri_render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("renderD") {
                Some(entry.path())
            } else {
                None
            }
        })
        .collect();
    nodes.sort();
    nodes
}

fn probe_vaapi_encoder_on_node(node: &Path, encoder: &str, extra_args: &[&str]) -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-loglevel", "error", "-vaapi_device"])
        .arg(node)
        .args([
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-vf",
            "format=nv12,hwupload",
            "-c:v",
            encoder,
        ])
        .args(extra_args)
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(cmd.status(), Ok(s) if s.success())
}

pub fn probe_nvenc() -> bool {
    *DETECTED_NVENC.get_or_init(|| probe_nvenc_encoder("h264_nvenc"))
}

pub fn probe_av1_nvenc() -> bool {
    *DETECTED_AV1_NVENC.get_or_init(|| probe_nvenc() && probe_nvenc_encoder("av1_nvenc"))
}

pub fn probe_vaapi_device() -> Option<&'static Path> {
    DETECTED_VAAPI_NODE
        .get_or_init(|| {
            collect_dri_render_nodes()
                .into_iter()
                .find(|node| probe_vaapi_encoder_on_node(node, "h264_vaapi", &[]))
        })
        .as_deref()
}

pub fn probe_vaapi() -> bool {
    probe_vaapi_device().is_some()
}

pub fn probe_vp9_vaapi() -> bool {
    *DETECTED_VP9_VAAPI.get_or_init(|| {
        let Some(node) = probe_vaapi_device() else {
            return false;
        };
        probe_vaapi_encoder_on_node(
            node,
            "vp9_vaapi",
            &["-rc_mode", "CQP", "-global_quality", "128"],
        )
    })
}

pub fn probe_av1_vaapi() -> bool {
    *DETECTED_AV1_VAAPI.get_or_init(|| {
        let Some(node) = probe_vaapi_device() else {
            return false;
        };
        probe_vaapi_encoder_on_node(
            node,
            "av1_vaapi",
            &["-rc_mode", "CQP", "-global_quality", "128"],
        )
    })
}

pub fn detect_hardware_acceleration() -> HwAccel {
    *DETECTED_HWACCEL.get_or_init(|| {
        if probe_nvenc() {
            crate::logger::info("Hardware acceleration detected: NVIDIA NVENC");
            HwAccel::Nvenc
        } else if probe_vaapi() {
            crate::logger::info("Hardware acceleration detected: VA-API");
            HwAccel::Vaapi
        } else {
            crate::logger::info("No hardware acceleration detected; using CPU software encoders");
            HwAccel::None
        }
    })
}

/// Kanonik 0-51 (x264) CRF ölçeğini 0-63 (libvpx-vp9 / libsvtav1) ölçeğine dönüştürür.
pub(super) fn map_crf_to_63(crf: u8) -> u8 {
    ((crf.min(51) as f32 * 63.0) / 51.0)
        .round()
        .clamp(0.0, 63.0) as u8
}

/// Kanonik 0-51 (x264) CRF ölçeğini VA-API VP9/AV1 için 1-255 global_quality ölçeğine dönüştürür.
pub(super) fn map_crf_to_vaapi_255(crf: u8) -> u8 {
    ((crf.min(51) as f32 / 51.0) * 255.0)
        .round()
        .clamp(1.0, 255.0) as u8
}

/// x264 önayar adlarını veya sayısal 0-13 değerlerini libsvtav1 tam sayı önayarına çevirir.
pub(super) fn map_svtav1_preset(preset: Option<&str>) -> String {
    let Some(raw) = preset.map(str::trim).filter(|s| !s.is_empty()) else {
        return "6".to_string();
    };
    let lower = raw.to_ascii_lowercase();
    if let Ok(n) = lower.parse::<u8>()
        && n <= 13
    {
        return n.to_string();
    }
    match lower.as_str() {
        "ultrafast" => "12",
        "superfast" => "10",
        "veryfast" => "8",
        "faster" => "7",
        "fast" => "6",
        "medium" => "6",
        "slow" => "4",
        "slower" => "3",
        "veryslow" => "2",
        _ => "6",
    }
    .to_string()
}

pub(super) fn active_vaapi_device_path() -> &'static Path {
    probe_vaapi_device().unwrap_or_else(|| Path::new("/dev/dri/renderD128"))
}

pub fn resolve_hwaccel(mode_opt: Option<&str>) -> HwAccel {
    match mode_opt.map(|s| s.trim().to_lowercase()).as_deref() {
        Some("nvenc") => {
            if probe_nvenc() {
                HwAccel::Nvenc
            } else {
                crate::logger::warn(
                    "NVENC requested but not supported on this device, falling back to CPU",
                );
                HwAccel::None
            }
        }
        Some("vaapi") => {
            if probe_vaapi() {
                HwAccel::Vaapi
            } else {
                crate::logger::warn(
                    "VA-API requested but not supported on this device, falling back to CPU",
                );
                HwAccel::None
            }
        }
        Some("none") | Some("cpu") => HwAccel::None,
        Some("auto") | None | Some("") => detect_hardware_acceleration(),
        _ => detect_hardware_acceleration(),
    }
}
