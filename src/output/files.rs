//! 文件输出：PNG 编码、原子写、默认路径。

use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::capture::Frame;
use crate::util::error::{AppError, Result};

/// 把画面编码为 PNG 并原子写入目标路径（先写临时文件，再 rename）。
pub fn save_png(frame: &Frame, path: &Path) -> Result<()> {
    let stride = (frame.width as usize).checked_mul(4).unwrap_or(0);
    if stride == 0
        || frame.height == 0
        || stride.checked_mul(frame.height as usize) != Some(frame.bgra.len())
    {
        return Err(AppError::msg("图像尺寸与像素数据不一致"));
    }

    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }

    if path.file_name().is_none() {
        return Err(AppError::msg(format!("无效的输出路径: {}", path.display())));
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (temporary, file) = loop {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = format!(".window-cap.{}.{serial}.tmp", std::process::id());
        let temporary = path.with_file_name(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };

    let result = encode_png(frame, stride, BufWriter::new(file))
        .and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.map_err(AppError::from)
}

fn encode_png(frame: &Frame, stride: usize, mut output: impl Write) -> io::Result<()> {
    let mut encoder = png::Encoder::new(&mut output, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(64 * 1024)?;
    let mut rgba = vec![0; stride];
    for bgra in frame.bgra.chunks_exact(stride) {
        for (dst, src) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(bgra.as_chunks::<4>().0)
        {
            *dst = [src[2], src[1], src[0], 255];
        }
        stream.write_all(&rgba)?;
    }
    stream.finish()?;
    writer.finish()?;
    output.flush()
}

/// 默认截图路径：`%USERPROFILE%\Pictures\Screenshots\Screen_<时间戳>.png`。
pub fn default_path() -> PathBuf {
    let directory = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Pictures")
        .join("Screenshots");
    path_in(&directory)
}

/// 在指定目录下生成一张新的截图路径。
pub fn path_in(directory: &Path) -> PathBuf {
    directory.join(format!("Screen_{}.png", timestamp()))
}

/// 本地时间戳：`YYYYMMDD_HHMMSS_mmm`。
fn timestamp() -> String {
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}_{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_reload_png() {
        let frame = Frame {
            width: 2,
            height: 2,
            origin: (0, 0),
            bgra: vec![
                0, 0, 255, 0, // 红
                0, 255, 0, 0, // 绿
                255, 0, 0, 0, // 蓝
                255, 255, 255, 0, // 白
            ],
        };

        let path = std::env::temp_dir().join(format!(
            "window-cap-test-{}-{}.png",
            std::process::id(),
            timestamp()
        ));
        save_png(&frame, &path).expect("保存失败");
        assert!(path.exists());

        let reloaded = image::open(&path).expect("读回失败").to_rgba8();
        assert_eq!(reloaded.width(), 2);
        assert_eq!(reloaded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(reloaded.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(reloaded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(reloaded.get_pixel(1, 1).0, [255, 255, 255, 255]);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn atomic_write_creates_parent_directories() {
        let directory = std::env::temp_dir().join(format!(
            "window-cap-dir-{}-{}",
            std::process::id(),
            timestamp()
        ));
        let path = directory.join("nested").join("capture.png");
        let frame = Frame {
            width: 1,
            height: 1,
            origin: (0, 0),
            bgra: vec![1, 2, 3, 0],
        };
        save_png(&frame, &path).expect("保存失败");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn png_replaces_existing_file_only_after_encoding() {
        let directory = std::env::temp_dir().join(format!(
            "window-cap-replace-{}-{}",
            std::process::id(),
            timestamp()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("capture.png");
        std::fs::write(&path, b"original").unwrap();
        let mut frame = Frame {
            width: 1,
            height: 1,
            origin: (0, 0),
            bgra: vec![],
        };
        assert!(save_png(&frame, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");

        frame.bgra = vec![12, 34, 56, 0];
        save_png(&frame, &path).unwrap();
        let pixels = image::open(&path).unwrap().into_rgba8();
        assert_eq!(pixels.get_pixel(0, 0).0, [56, 34, 12, 255]);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
