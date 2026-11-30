//! 剪贴板输出：把 `Frame` 写成 Windows 标准的 `CF_DIB`。

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

use crate::capture::Frame;
use crate::util::error::{AppError, Result};

/// Windows 标准剪贴板格式 `CF_DIB`（值为 8）。
const CF_DIB: u32 = 8;
/// Windows 标准剪贴板格式 `CF_UNICODETEXT`（值为 13）。
const CF_UNICODETEXT: u32 = 13;
/// `BITMAPINFOHEADER` 的字节数。
const DIB_HEADER_BYTES: usize = 40;

/// 把画面以 `CF_DIB` 放入剪贴板。
pub fn put(frame: &Frame) -> Result<()> {
    let stride = (frame.width as usize).checked_mul(4).unwrap_or(0);
    let pixels = frame.bgra.len();
    if stride == 0
        || frame.height == 0
        || frame.width > i32::MAX as u32
        || frame.height > i32::MAX as u32
        || stride.checked_mul(frame.height as usize) != Some(pixels)
        || u32::try_from(pixels).is_err()
    {
        return Err(AppError::msg("剪贴板图像尺寸与像素数据不一致"));
    }

    let size = DIB_HEADER_BYTES
        .checked_add(pixels)
        .filter(|&size| size <= isize::MAX as usize)
        .ok_or_else(|| AppError::msg("剪贴板图像尺寸超出限制"))?;
    // SAFETY: 内存已清零，仅锁定期间作为可变切片访问；提交成功后所有权归系统。
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size)?;
        let result = (|| -> Result<()> {
            let pointer = GlobalLock(memory);
            if pointer.is_null() {
                return Err(AppError::msg("GlobalLock 失败"));
            }
            write_dib(
                frame,
                stride,
                std::slice::from_raw_parts_mut(pointer.cast(), size),
            );
            let _ = GlobalUnlock(memory);

            // 编码完成再打开剪贴板，缩短持有时间。
            for attempt in 0.. {
                match OpenClipboard(None) {
                    Ok(()) => break,
                    Err(error) if attempt == 2 => return Err(error.into()),
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                }
            }
            let result =
                EmptyClipboard().and_then(|()| SetClipboardData(CF_DIB, Some(HANDLE(memory.0))));
            let _ = CloseClipboard();
            result?;
            Ok(())
        })();
        if result.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        result
    }
}

/// 在 `seconds` 秒后清空剪贴板；若期间用户复制了别的内容则保留。
pub fn schedule_clear(seconds: u64) {
    if seconds == 0 {
        return;
    }
    let sequence = unsafe { GetClipboardSequenceNumber() };
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        if unsafe { GetClipboardSequenceNumber() } != sequence {
            return;
        }
        unsafe {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                let _ = CloseClipboard();
                ::log::info!("剪贴板已按配置自动清空");
            }
        }
    });
}

/// 把文本以 `CF_UNICODETEXT` 放入剪贴板（取色复制用）。
pub fn put_text(text: &str) -> Result<()> {
    let data: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = data.len() * 2;
    let mut last_error: Option<windows::core::Error> = None;

    // 与图片复制一致：剪贴板可能被占用，最多重试 3 次。
    for attempt in 0..3 {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                let result = unsafe {
                    (|| -> Result<()> {
                        EmptyClipboard()?;
                        let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
                        let pointer = GlobalLock(hglobal);
                        if pointer.is_null() {
                            let _ = GlobalFree(Some(hglobal));
                            return Err(AppError::msg("GlobalLock 失败"));
                        }
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr() as *const u8,
                            pointer as *mut u8,
                            bytes,
                        );
                        let _ = GlobalUnlock(hglobal);

                        match SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hglobal.0))) {
                            Ok(_) => Ok(()),
                            Err(error) => {
                                let _ = GlobalFree(Some(hglobal));
                                Err(error.into())
                            }
                        }
                    })()
                };
                let _ = unsafe { CloseClipboard() };
                result?;
                return Ok(());
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }

    Err(last_error
        .map(AppError::from)
        .unwrap_or_else(|| AppError::msg("剪贴板被其他程序占用")))
}

/// 读回剪贴板文本；剪贴板被占用或没有文本时返回错误。
pub fn get_text() -> Result<String> {
    let mut last_error: Option<windows::core::Error> = None;
    for attempt in 0..3 {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                let result = unsafe {
                    (|| -> Result<String> {
                        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
                            return Err(AppError::msg("剪贴板中没有文本"));
                        }
                        let handle = GetClipboardData(CF_UNICODETEXT)?;
                        if handle.0.is_null() {
                            return Err(AppError::msg("剪贴板文本为空"));
                        }
                        let pointer = GlobalLock(HGLOBAL(handle.0)) as *const u16;
                        if pointer.is_null() {
                            return Err(AppError::msg("读取剪贴板文本失败"));
                        }
                        let mut length = 0usize;
                        while *pointer.add(length) != 0 {
                            length += 1;
                        }
                        let text =
                            String::from_utf16_lossy(std::slice::from_raw_parts(pointer, length));
                        let _ = GlobalUnlock(HGLOBAL(handle.0));
                        Ok(text)
                    })()
                };
                let _ = unsafe { CloseClipboard() };
                return result;
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
    Err(last_error
        .map(AppError::from)
        .unwrap_or_else(|| AppError::msg("剪贴板被其他程序占用")))
}

/// 读回剪贴板中 `CF_DIB` 的字节数；没有该格式时返回 `None`。
pub fn probe_dib() -> Result<Option<usize>> {
    unsafe {
        OpenClipboard(None)?;
        let result = (|| -> windows::core::Result<Option<usize>> {
            if IsClipboardFormatAvailable(CF_DIB).is_err() {
                return Ok(None);
            }
            let handle = GetClipboardData(CF_DIB)?;
            if handle.0.is_null() {
                return Ok(None);
            }
            Ok(Some(GlobalSize(HGLOBAL(handle.0))))
        })();
        let _ = CloseClipboard();
        result.map_err(AppError::from)
    }
}

/// 编码为 `BITMAPINFOHEADER` + 自底向上 BGRA（32bpp，alpha=255）。
fn write_dib(frame: &Frame, stride: usize, out: &mut [u8]) {
    // 头部字段均为小端。
    out[..DIB_HEADER_BYTES].fill(0);
    out[0..4].copy_from_slice(&(DIB_HEADER_BYTES as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(frame.width as i32).to_le_bytes());
    out[8..12].copy_from_slice(&(frame.height as i32).to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&32u16.to_le_bytes());
    out[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out[20..24].copy_from_slice(&(frame.bgra.len() as u32).to_le_bytes());

    let source = frame.bgra.chunks_exact(stride).rev();
    for (dst, src) in out[DIB_HEADER_BYTES..].chunks_exact_mut(stride).zip(source) {
        for (dst, src) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            *dst = [src[0], src[1], src[2], 255];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_header_and_bottom_up_order() {
        let frame = Frame {
            width: 2,
            height: 2,
            origin: (0, 0),
            bgra: vec![
                0, 0, 255, 0, // 顶行左：红
                0, 255, 0, 0, // 顶行右：绿
                255, 0, 0, 0, // 底行左：蓝
                255, 255, 255, 0, // 底行右：白
            ],
        };

        let mut dib = [0xff; DIB_HEADER_BYTES + 16];
        write_dib(&frame, 8, &mut dib);
        assert_eq!(dib.len(), DIB_HEADER_BYTES + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[12..14].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        assert_eq!(u32::from_le_bytes(dib[16..20].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(dib[20..24].try_into().unwrap()), 16);
        assert_eq!(&dib[24..40], &[0; 16]);

        // 第一行数据应来自图像最后一行；alpha 统一为 255。
        assert_eq!(&dib[40..44], &[255, 0, 0, 255]);
        assert_eq!(&dib[44..48], &[255, 255, 255, 255]);
        assert_eq!(&dib[48..52], &[0, 0, 255, 255]);
        assert_eq!(&dib[52..56], &[0, 255, 0, 255]);
    }
}
