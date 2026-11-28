//! 长截图拼接：在相邻帧之间寻找纵向重叠，并追加新内容。

use crate::capture::Frame;

/// 参与探测的顶部行数（实际每 2 行取 1 行）。
const PROBE_ROWS: i32 = 48;
/// 新帧至少要有这么多行新内容，否则视为没有滚动。
const MIN_NEW_ROWS: i32 = 8;
/// 探测阶段的平均灰度误差上限。
const PROBE_THRESHOLD: f32 = 8.0;
/// 全量校验阶段的平均灰度误差上限。
const VERIFY_THRESHOLD: f32 = 6.0;
/// 唯一性要求：次优候选要比最优差至少这么多。
const UNIQUE_MARGIN: f32 = 0.8;
/// 固定页头/页脚检测：两条带平均差低于该值视为相同。
const FIXED_BAND_THRESHOLD: f32 = 2.5;
/// 整帧平均差低于该值时视为画面没有滚动（容忍轻微动画/光标变化）。
const NO_SCROLL_THRESHOLD: f32 = 2.5;

/// 一次追加的结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AddOutcome {
    /// 找到了重叠并追加了新内容。
    Appended {
        rows: u32,
        truncated: bool,
        fixed_header: bool,
        fixed_footer: bool,
    },
    /// 画面没有滚动（与上一帧几乎一致）。
    NoScroll,
    /// 找不到可靠的重叠区域。
    NoOverlap {
        fixed_header: bool,
        fixed_footer: bool,
    },
    /// 多个候选重叠得分接近，无法确定。
    Ambiguous,
    /// 帧尺寸与拼接目标不一致。
    SizeMismatch,
}

/// 增量拼接器；持有已拼接像素与上一帧。
pub struct Stitcher {
    width: u32,
    /// 每帧的固定高度（所有帧必须一致）。
    frame_height: u32,
    /// 当前拼接结果高度。
    height: u32,
    origin: (i32, i32),
    bgra: Vec<u8>,
    last: Frame,
    max_height: i64,
    truncated: bool,
}

impl Stitcher {
    /// 用第一帧创建拼接器；`max_height <= 0` 表示不限高度。
    pub fn new(first: Frame, max_height: i64) -> Self {
        let (width, height, origin, bgra) =
            (first.width, first.height, first.origin, first.bgra.clone());
        Self {
            width,
            frame_height: height,
            height,
            origin,
            bgra,
            last: first,
            max_height,
            truncated: false,
        }
    }

    /// 当前拼接结果高度。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 当前拼接结果宽度。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 当前拼接结果的像素（BGRA，自顶向下）与宽高，供实时预览读取。
    pub fn pixels(&self) -> (&[u8], u32, u32) {
        (&self.bgra, self.width, self.height)
    }

    /// 是否已因最大高度截断。
    #[allow(dead_code)] // 目前由单测与调试使用，悬浮控制条改用 AddOutcome 判断。
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// 尝试把新帧追加到当前结果。
    pub fn add(&mut self, frame: Frame) -> AddOutcome {
        if frame.width != self.width || frame.height != self.frame_height {
            return AddOutcome::SizeMismatch;
        }
        if frame.bgra == self.last.bgra || frame_diff(&self.last, &frame) < NO_SCROLL_THRESHOLD {
            return AddOutcome::NoScroll;
        }

        let band = band_height(self.frame_height);
        let fixed_header = band_diff(&self.last, &frame, 0, band) < FIXED_BAND_THRESHOLD;
        let footer_start = (self.frame_height as i32 - band).max(0);
        let fixed_footer = band_diff(&self.last, &frame, footer_start, band) < FIXED_BAND_THRESHOLD;

        let overlap = match find_overlap(&self.last, &frame) {
            OverlapResult::Found(overlap) => overlap,
            OverlapResult::NoOverlap => {
                // 关键：即使这次没拼上，也把参考帧推进到当前画面。
                // 否则页面内容一变，之后所有帧都会和旧参考帧比较，永远拼不上。
                self.last = frame;
                return AddOutcome::NoOverlap {
                    fixed_header,
                    fixed_footer,
                };
            }
            OverlapResult::Ambiguous => {
                self.last = frame;
                return AddOutcome::Ambiguous;
            }
        };

        let new_rows = self.frame_height as i32 - overlap;
        if new_rows < MIN_NEW_ROWS {
            return AddOutcome::NoScroll;
        }

        let mut rows_to_copy = new_rows as u32;
        let mut truncated = self.truncated;
        if self.max_height > 0 {
            let remaining = (self.max_height - self.height as i64).max(0) as u32;
            if rows_to_copy > remaining {
                rows_to_copy = remaining;
                truncated = true;
            }
        }
        if rows_to_copy == 0 {
            self.truncated = true;
            return AddOutcome::Appended {
                rows: 0,
                truncated: true,
                fixed_header,
                fixed_footer,
            };
        }

        let row_bytes = self.width as usize * 4;
        let start = overlap as usize * row_bytes;
        let bytes = rows_to_copy as usize * row_bytes;
        self.bgra
            .extend_from_slice(&frame.bgra[start..start + bytes]);
        self.height += rows_to_copy;
        self.truncated = truncated;
        self.last = frame;

        AddOutcome::Appended {
            rows: rows_to_copy,
            truncated,
            fixed_header,
            fixed_footer,
        }
    }

    /// 结束拼接并返回完整帧。
    pub fn finish(self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            origin: self.origin,
            bgra: self.bgra,
        }
    }
}

/// 重叠搜索结果。
enum OverlapResult {
    Found(i32),
    NoOverlap,
    Ambiguous,
}

/// 在 `previous` 与 `next` 之间寻找纵向重叠行数。
fn find_overlap(previous: &Frame, next: &Frame) -> OverlapResult {
    let height = next.height as i32;
    if height < PROBE_ROWS + MIN_NEW_ROWS {
        return OverlapResult::NoOverlap;
    }
    let (step, columns) = sample_columns(next.width as i32);
    if columns < 4 {
        return OverlapResult::NoOverlap;
    }
    let previous_gray = gray_rows(previous, step, columns);
    let next_gray = gray_rows(next, step, columns);

    let min_overlap = PROBE_ROWS.max(16);
    // 必须搜索到几乎整帧的重叠：小于 MIN_NEW_ROWS 的滚动也要先识别出来，
    // 否则会被误判成 8 行新内容；保持参考帧不动，等滚动累积够再追加。
    let max_overlap = height - 1;
    let probe_stride = 2;
    let probe_rows = (PROBE_ROWS / probe_stride).max(1) as usize;

    let mut best: Option<(i32, f32)> = None;
    let mut second: Option<(i32, f32)> = None;

    for overlap in min_overlap..=max_overlap {
        let mut sum = 0u64;
        for row in (0..PROBE_ROWS).step_by(probe_stride as usize) {
            let next_row = row as usize * columns;
            let previous_row = (height - overlap + row) as usize * columns;
            for column in 0..columns {
                sum += u64::from(
                    next_gray[next_row + column].abs_diff(previous_gray[previous_row + column]),
                );
            }
        }
        let score = sum as f32 / (probe_rows * columns) as f32;

        match best {
            None => best = Some((overlap, score)),
            Some((best_overlap, best_score)) => {
                if score < best_score {
                    if (overlap - best_overlap).abs() > 3 {
                        second = Some((best_overlap, best_score));
                    }
                    best = Some((overlap, score));
                } else if (overlap - best_overlap).abs() > 3
                    && second.map(|(_, value)| score < value).unwrap_or(true)
                {
                    second = Some((overlap, score));
                }
            }
        }
    }

    let Some((overlap, best_score)) = best else {
        return OverlapResult::NoOverlap;
    };
    if best_score > PROBE_THRESHOLD {
        return OverlapResult::NoOverlap;
    }
    if let Some((_, second_score)) = second
        && second_score < best_score + UNIQUE_MARGIN
    {
        return OverlapResult::Ambiguous;
    }

    // 用完整重叠区域复核，避免顶部条带偶然相似。
    let verify_step = 2;
    let mut sum = 0u64;
    let mut samples = 0usize;
    for row in (0..overlap).step_by(verify_step as usize) {
        let next_row = row as usize * columns;
        let previous_row = (height - overlap + row) as usize * columns;
        for column in 0..columns {
            sum += u64::from(
                next_gray[next_row + column].abs_diff(previous_gray[previous_row + column]),
            );
            samples += 1;
        }
    }
    if samples == 0 || sum as f32 / samples as f32 > VERIFY_THRESHOLD {
        return OverlapResult::NoOverlap;
    }

    OverlapResult::Found(overlap)
}

/// 采样列：跳过左右边缘（右侧通常是滚动条）。
fn sample_columns(width: i32) -> (usize, usize) {
    let left = 8.min(width / 4);
    let right = (width - 24).max(left + 1).min(width);
    let usable = (right - left).max(1);
    let step = (usable / 400).max(1);
    let columns = (usable / step).max(1);
    (step as usize, columns as usize)
}

/// 生成采样列的灰度行数据。
fn gray_rows(frame: &Frame, step: usize, columns: usize) -> Vec<u8> {
    let width = frame.width as usize;
    let left = 8.min(width / 4);
    let height = frame.height as usize;
    let mut gray = vec![0u8; height * columns];
    for row in 0..height {
        let row_offset = row * width * 4;
        for column in 0..columns {
            let x = left + column * step;
            if x >= width {
                continue;
            }
            let offset = row_offset + x * 4;
            let (b, g, r) = (
                frame.bgra[offset] as u32,
                frame.bgra[offset + 1] as u32,
                frame.bgra[offset + 2] as u32,
            );
            gray[row * columns + column] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
    gray
}

/// 两帧整体平均灰度差（抽行）。
fn frame_diff(left: &Frame, right: &Frame) -> f32 {
    let width = left.width as i32;
    let (step, columns) = sample_columns(width);
    let left_gray = gray_rows(left, step, columns);
    let right_gray = gray_rows(right, step, columns);
    let mut sum = 0u64;
    let mut samples = 0usize;
    for row in (0..left.height as i32).step_by(4) {
        for column in 0..columns {
            sum += u64::from(
                left_gray[row as usize * columns + column]
                    .abs_diff(right_gray[row as usize * columns + column]),
            );
            samples += 1;
        }
    }
    if samples == 0 {
        f32::INFINITY
    } else {
        sum as f32 / samples as f32
    }
}

/// 指定行带内的平均灰度差。
fn band_diff(left: &Frame, right: &Frame, start: i32, height: i32) -> f32 {
    let width = left.width as i32;
    let (step, columns) = sample_columns(width);
    let left_gray = gray_rows(left, step, columns);
    let right_gray = gray_rows(right, step, columns);
    let mut sum = 0u64;
    let mut samples = 0usize;
    for row in start.max(0)..(start + height).min(left.height as i32) {
        for column in 0..columns {
            sum += u64::from(
                left_gray[row as usize * columns + column]
                    .abs_diff(right_gray[row as usize * columns + column]),
            );
            samples += 1;
        }
    }
    if samples == 0 {
        f32::INFINITY
    } else {
        sum as f32 / samples as f32
    }
}

fn band_height(height: u32) -> i32 {
    ((height as i32) / 10).clamp(8, 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成可复现的噪点页面行，避免纯色行导致重叠歧义。
    fn page(width: u32, height: u32, seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(2_654_435_761).max(1);
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            bytes.push((state & 0xFF) as u8);
            bytes.push(((state >> 8) & 0xFF) as u8);
            bytes.push(((state >> 16) & 0xFF) as u8);
            bytes.push(255);
        }
        bytes
    }

    fn frame_from_page(width: u32, page_bgra: &[u8], start_row: u32, height: u32) -> Frame {
        let row_bytes = width as usize * 4;
        let start = start_row as usize * row_bytes;
        Frame {
            width,
            height,
            origin: (0, 0),
            bgra: page_bgra[start..start + height as usize * row_bytes].to_vec(),
        }
    }

    #[test]
    fn stitches_overlapping_frames() {
        let width = 120;
        let page_height = 300;
        let bytes = page(width, page_height, 7);
        let first = frame_from_page(width, &bytes, 0, 160);
        let second = frame_from_page(width, &bytes, 100, 160);
        let third = frame_from_page(width, &bytes, 140, 160);

        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(second),
            AddOutcome::Appended { rows: 100, .. }
        ));
        let outcome = stitcher.add(third);
        eprintln!("third outcome: {outcome:?}");
        assert!(matches!(outcome, AddOutcome::Appended { rows: 40, .. }));
        let result = stitcher.finish();
        assert_eq!(result.height, page_height);
        assert_eq!(result.bgra, bytes, "拼接结果应与原页面逐像素一致");
    }

    #[test]
    fn rejects_unrelated_frames() {
        let width = 120;
        let first = frame_from_page(width, &page(width, 160, 1), 0, 160);
        let other = frame_from_page(width, &page(width, 160, 2), 0, 160);
        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(other),
            AddOutcome::NoOverlap { .. } | AddOutcome::Ambiguous
        ));
    }

    #[test]
    fn identical_frame_reports_no_scroll() {
        let width = 120;
        let bytes = page(width, 160, 3);
        let first = frame_from_page(width, &bytes, 0, 160);
        let same = frame_from_page(width, &bytes, 0, 160);
        let mut stitcher = Stitcher::new(first, -1);
        assert_eq!(stitcher.add(same), AddOutcome::NoScroll);
    }

    #[test]
    fn nearly_identical_frame_reports_no_scroll() {
        let width = 120;
        let bytes = page(width, 160, 8);
        let first = frame_from_page(width, &bytes, 0, 160);
        let mut changed = first.clone();
        // 只改一小块（模拟视频/动画），整体仍视为未滚动。
        for y in 0..8 {
            for x in 0..8 {
                let offset = (y * width as usize + x) * 4;
                changed.bgra[offset] = 255;
            }
        }
        let mut stitcher = Stitcher::new(first, -1);
        assert_eq!(stitcher.add(changed), AddOutcome::NoScroll);
    }

    #[test]
    fn stitches_scrolling_frames_with_small_animation() {
        let width = 120;
        let page_height = 400;
        let bytes = page(width, page_height, 12);
        let mut first = frame_from_page(width, &bytes, 0, 160);
        let mut second = frame_from_page(width, &bytes, 100, 160);
        let mut third = frame_from_page(width, &bytes, 200, 160);
        // 每帧左上角有一个会闪烁的小块（固定 overlay，不随页面滚动）。
        for (index, frame) in [&mut first, &mut second, &mut third].iter_mut().enumerate() {
            let color = if index % 2 == 0 { 255 } else { 0 };
            for y in 0..8 {
                for x in 0..8 {
                    let offset = (y * width as usize + x) * 4;
                    frame.bgra[offset] = color;
                }
            }
        }

        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(second),
            AddOutcome::Appended { rows: 100, .. }
        ));
        assert!(matches!(
            stitcher.add(third),
            AddOutcome::Appended { rows: 100, .. }
        ));
        assert_eq!(stitcher.height(), 360);
    }

    #[test]
    fn small_scroll_steps_accumulate() {
        let width = 120;
        let bytes = page(width, 300, 31);
        let first = frame_from_page(width, &bytes, 0, 160);
        let tiny = frame_from_page(width, &bytes, 4, 160);
        let enough = frame_from_page(width, &bytes, 8, 160);

        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(stitcher.add(tiny), AddOutcome::NoScroll));
        assert!(matches!(
            stitcher.add(enough),
            AddOutcome::Appended { rows: 8, .. }
        ));
        assert_eq!(stitcher.height(), 168);
    }

    #[test]
    fn recovers_after_content_change() {
        let width = 120;
        let old_page = page(width, 400, 21);
        let new_page = page(width, 400, 22);
        let first = frame_from_page(width, &old_page, 0, 160);
        let changed = frame_from_page(width, &new_page, 100, 160);
        let next = frame_from_page(width, &new_page, 200, 160);

        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(changed),
            AddOutcome::NoOverlap { .. } | AddOutcome::Ambiguous
        ));
        // 内容变化导致上一帧没拼上，但参考帧必须前进；
        // 下一帧应能和“变化后的当前帧”接上，而不是永远卡在旧参考帧。
        assert!(matches!(
            stitcher.add(next),
            AddOutcome::Appended { rows: 100, .. }
        ));
        assert_eq!(stitcher.height(), 260);
    }

    #[test]
    fn max_height_truncates_appended_rows() {
        let width = 120;
        let bytes = page(width, 300, 4);
        let first = frame_from_page(width, &bytes, 0, 160);
        let second = frame_from_page(width, &bytes, 100, 160);
        let mut stitcher = Stitcher::new(first, 200);
        match stitcher.add(second) {
            AddOutcome::Appended {
                rows, truncated, ..
            } => {
                assert_eq!(rows, 40);
                assert!(truncated);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(stitcher.height(), 200);
        assert!(stitcher.truncated());
    }

    #[test]
    fn fixed_header_is_reported_when_overlap_fails() {
        let width = 120;
        let mut first = frame_from_page(width, &page(width, 160, 5), 0, 160);
        let mut second = frame_from_page(width, &page(width, 160, 6), 0, 160);
        // 顶部 16 行固定页头。
        let header = page(width, 16, 99);
        first.bgra[..header.len()].copy_from_slice(&header);
        second.bgra[..header.len()].copy_from_slice(&header);

        let mut stitcher = Stitcher::new(first, -1);
        match stitcher.add(second) {
            AddOutcome::NoOverlap {
                fixed_header: true, ..
            } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}
