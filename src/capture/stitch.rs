//! 长截图拼接：用可辨认的像素行估计纵向位移，并校验接缝两侧的重叠区域。

use std::collections::HashMap;

use crate::capture::Frame;

const TILES: usize = 8;
const SAMPLE_COLUMNS: usize = 256;
const MAX_OCCURRENCES: usize = 4;
const MIN_VOTES: usize = 6;
const MAX_CANDIDATES: usize = 24;
const ERROR_MARGIN: f32 = 0.015;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddOutcome {
    Appended { rows: u32, at_limit: bool },
    NoScroll,
    NoOverlap,
    Ambiguous,
    Backward,
    SizeMismatch,
}

#[derive(Clone, Copy, Default)]
struct FixedBands {
    top: usize,
    bottom: usize,
}

/// 参考帧始终对应已经写入结果的最后一个视口。
pub struct Stitcher {
    image: Frame,
    last: Samples,
    bands: FixedBands,
    max_height: u32,
}

impl Stitcher {
    /// `max_height <= 0` 表示不限高度。
    pub fn new(mut first: Frame, max_height: i64) -> Self {
        let last = Samples::new(&first);
        let max_height = if max_height > 0 {
            u32::try_from(max_height).unwrap_or(u32::MAX)
        } else {
            u32::MAX
        };
        first.height = first.height.min(max_height);
        first
            .bgra
            .truncate(first.height as usize * first.width as usize * 4);
        Self {
            image: first,
            last,
            bands: FixedBands::default(),
            max_height,
        }
    }

    pub fn at_limit(&self) -> bool {
        self.image.height >= self.max_height
    }

    pub fn pixels(&self) -> (&[u8], u32, u32) {
        (&self.image.bgra, self.image.width, self.image.height)
    }

    pub fn add(&mut self, frame: Frame) -> AddOutcome {
        if frame.width != self.image.width || frame.height as usize != self.last.rows.len() {
            return AddOutcome::SizeMismatch;
        }
        if self.at_limit() {
            return AddOutcome::Appended {
                rows: 0,
                at_limit: true,
            };
        }

        let next = Samples::new(&frame);
        let (shift, bands) = match self.last.align(&next, self.bands) {
            Alignment::Still => return AddOutcome::NoScroll,
            Alignment::Unknown => return AddOutcome::NoOverlap,
            Alignment::Ambiguous => return AddOutcome::Ambiguous,
            Alignment::Backward => return AddOutcome::Backward,
            Alignment::Forward { shift, bands } => (shift, bands),
        };

        // 移除旧视口的页脚，从内容边界追加，再带上新视口的页脚。
        let row_bytes = self.image.width as usize * 4;
        let start = (next.rows.len() - bands.bottom - shift) * row_bytes;
        let rows = (shift as u32).min(self.max_height - self.image.height);
        let retained_rows = self.image.height as usize - bands.bottom;
        self.image.height += rows;
        let copy_rows = self.image.height as usize - retained_rows;
        self.image.bgra.truncate(retained_rows * row_bytes);
        self.image
            .bgra
            .extend_from_slice(&frame.bgra[start..start + copy_rows * row_bytes]);
        self.last = next;
        self.bands = bands;
        AddOutcome::Appended {
            rows,
            at_limit: self.at_limit(),
        }
    }

    pub fn finish(self) -> Frame {
        self.image
    }
}

enum Alignment {
    Still,
    Unknown,
    Ambiguous,
    Backward,
    Forward { shift: usize, bands: FixedBands },
}

struct MatchQuality {
    error: f32,
    unique_hits: usize,
}

#[derive(Default)]
struct Occurrences {
    rows: [usize; MAX_OCCURRENCES],
    count: usize,
}

impl Occurrences {
    fn push(&mut self, row: usize) {
        if self.count < MAX_OCCURRENCES {
            self.rows[self.count] = row;
        }
        self.count += 1;
    }

    fn rare_rows(&self) -> &[usize] {
        if self.count <= MAX_OCCURRENCES {
            &self.rows[..self.count]
        } else {
            &[]
        }
    }
}

struct Samples {
    rows: Vec<[u64; TILES]>,
    index: [HashMap<u64, Occurrences>; TILES],
    frequencies: Vec<[usize; TILES]>,
    tiles: usize,
}

impl Samples {
    fn new(frame: &Frame) -> Self {
        let width = frame.width as usize;
        // 跳过常见的滚动条与截图边缘，窄选区保留大部分宽度。
        let left = 8.min(width / 8);
        let usable = width - left - 24.min(width / 8);
        let columns = usable.min(SAMPLE_COLUMNS);
        let tiles = columns.min(TILES);
        let mut rows = Vec::with_capacity(frame.height as usize);
        let mut index: [_; TILES] = std::array::from_fn(|_| HashMap::new());

        for (y, pixels) in frame.bgra.chunks_exact(width * 4).enumerate() {
            let mut row = [0xcbf2_9ce4_8422_2325u64; TILES];
            for column in 0..columns {
                let x = left + column * usable / columns;
                let pixel = &pixels[x * 4..][..3];
                let rgb = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]);
                let tile = column * tiles / columns;
                row[tile] = (row[tile] ^ u64::from(rgb)).wrapping_mul(0x0100_0000_01b3);
            }
            for (tile, &signature) in row[..tiles].iter().enumerate() {
                index[tile]
                    .entry(signature)
                    .or_insert_with(Occurrences::default)
                    .push(y);
            }
            rows.push(row);
        }
        let frequencies = rows
            .iter()
            .map(|row| {
                let mut counts = [0; TILES];
                for tile in 0..tiles {
                    counts[tile] = index[tile][&row[tile]].count;
                }
                counts
            })
            .collect();
        Self {
            rows,
            index,
            frequencies,
            tiles,
        }
    }

    fn align(&self, next: &Self, known: FixedBands) -> Alignment {
        if self.rows == next.rows {
            return Alignment::Still;
        }

        let height = self.rows.len();
        let min_overlap = (height / 5).clamp(8, 32);
        if height <= min_overlap {
            return Alignment::Unknown;
        }
        let max_shift = height - min_overlap;
        let mut votes = vec![0usize; 2 * max_shift + 1];
        // 留白等频繁重复的区域不参与投票。分列投票能容忍局部动画。
        for (y, row) in next.rows.iter().enumerate() {
            for (tile, &signature) in row[..self.tiles].iter().enumerate() {
                if signature == self.rows[y][tile] || next.frequencies[y][tile] > MAX_OCCURRENCES {
                    continue;
                }
                let Some(positions) = self.index[tile].get(&signature) else {
                    continue;
                };
                for &position in positions.rare_rows() {
                    if position.abs_diff(y) <= max_shift {
                        votes[max_shift + position - y] += 1;
                    }
                }
            }
        }

        let candidates: Vec<_> = votes
            .into_iter()
            .enumerate()
            .filter(|&(_, count)| count >= MIN_VOTES)
            .map(|(index, _)| index)
            .collect();
        if candidates.len() > MAX_CANDIDATES {
            return Alignment::Ambiguous;
        }

        // 票数只筛候选。重复排版时，错误的小位移可能因重叠更长而获得更多票。
        let mut matches = Vec::new();
        if let Some(quality) = self.match_quality(next, 0, known, min_overlap) {
            matches.push((Alignment::Still, quality));
        }
        let stable_edges = self.stable_edges(next);
        for index in candidates {
            let shift = index.abs_diff(max_shift);
            let forward = index > max_shift;
            let (from, to) = if forward { (self, next) } else { (next, self) };
            let bands = from.fixed_bands(to, shift, known, stable_edges);
            let Some(quality) = from.match_quality(to, shift, bands, min_overlap) else {
                continue;
            };
            let alignment = if forward {
                Alignment::Forward { shift, bands }
            } else {
                Alignment::Backward
            };
            matches.push((alignment, quality));
        }
        let Some(error) = matches
            .iter()
            .map(|(_, quality)| quality.error)
            .min_by(f32::total_cmp)
        else {
            return Alignment::Unknown;
        };
        matches.retain(|(_, quality)| quality.error - error < ERROR_MARGIN);
        // 短重叠可能刚好落在重复的段落里。误差相近时，要求一方拥有明显更多的唯一纹理。
        matches.sort_unstable_by_key(|(_, quality)| std::cmp::Reverse(quality.unique_hits));
        let mut matches = matches.into_iter();
        let (best, quality) = matches.next().expect("the lowest-error match is retained");
        if let Some((_, rival)) = matches.next()
            && quality.unique_hits < (2 * rival.unique_hits).max(rival.unique_hits + MIN_VOTES)
        {
            return Alignment::Ambiguous;
        }
        best
    }

    fn stable_edges(&self, next: &Self) -> FixedBands {
        let limit = self.rows.len() / 3;
        let stable =
            |(a, b): (&[u64; TILES], &[u64; TILES])| self.equal_tiles(a, b) * 8 >= self.tiles * 7;
        let pairs = self.rows.iter().zip(&next.rows);
        FixedBands {
            top: pairs
                .clone()
                .take(limit)
                .take_while(|&pair| stable(pair))
                .count(),
            bottom: pairs
                .rev()
                .take(limit)
                .take_while(|&pair| stable(pair))
                .count(),
        }
    }

    /// 只有边缘纹理支持零位移、同时反对正文位移时，才把稳定边缘视为固定栏。
    fn fixed_bands(
        &self,
        next: &Self,
        shift: usize,
        known: FixedBands,
        edges: FixedBands,
    ) -> FixedBands {
        let height = self.rows.len();
        let top = (0..edges.top.min(height - shift))
            .any(|y| self.fixed_row(next, y, &self.rows[y + shift]));
        let bottom = (height.saturating_sub(edges.bottom).max(shift)..height)
            .any(|y| self.fixed_row(next, y, &next.rows[y - shift]));
        FixedBands {
            top: if top {
                known.top.max(edges.top)
            } else {
                known.top
            },
            bottom: if bottom {
                known.bottom.max(edges.bottom)
            } else {
                known.bottom
            },
        }
    }

    fn fixed_row(&self, next: &Self, y: usize, shifted: &[u64; TILES]) -> bool {
        self.rows[y][..self.tiles]
            .iter()
            .enumerate()
            .any(|(tile, &signature)| {
                signature == next.rows[y][tile]
                    && signature != shifted[tile]
                    && self.frequencies[y][tile] <= MAX_OCCURRENCES
                    && next.frequencies[y][tile] <= MAX_OCCURRENCES
            })
    }

    fn match_quality(
        &self,
        next: &Self,
        shift: usize,
        bands: FixedBands,
        min_overlap: usize,
    ) -> Option<MatchQuality> {
        let end = (self.rows.len() - bands.bottom).saturating_sub(shift);
        let overlap = end.saturating_sub(bands.top);
        if overlap < min_overlap {
            return None;
        }

        let mut errors = 0;
        let mut seam_errors = 0;
        let mut distinctive = 0;
        let mut distinctive_errors = 0;
        let mut evidence_rows = 0;
        let mut unique_hits = 0;
        for y in bands.top..end {
            let previous = &self.rows[y + shift];
            let current = &next.rows[y];
            let mut evidence = false;
            for tile in 0..self.tiles {
                let before = self.frequencies[y + shift][tile];
                let after = next.frequencies[y][tile];
                let distinct_before = before <= MAX_OCCURRENCES;
                let distinct_after = after <= MAX_OCCURRENCES;
                let same = previous[tile] == current[tile];
                let supports_shift = shift == 0 || current[tile] != self.rows[y][tile];
                errors += usize::from(!same);
                seam_errors += usize::from(!same && y >= end - min_overlap);
                distinctive += usize::from(distinct_before || distinct_after);
                distinctive_errors += usize::from(!same && (distinct_before || distinct_after));
                evidence |= same && distinct_before && distinct_after && supports_shift;
                unique_hits += usize::from(same && before == 1 && after == 1 && supports_shift);
            }
            evidence_rows += usize::from(evidence);
        }
        let samples = overlap * self.tiles;
        if (shift != 0 && (evidence_rows < 2 || seam_errors * 5 > min_overlap * self.tiles))
            || errors * 5 > samples
        {
            return None;
        }
        if shift == 0 && (distinctive == 0 || distinctive_errors * 5 > distinctive) {
            return None;
        }
        // 文字等可辨认内容的差异比大片空白更有区分力。
        let overall = errors as f32 / samples as f32;
        let detail = distinctive_errors as f32 / distinctive.max(1) as f32;
        Some(MatchQuality {
            error: 0.25 * overall + 0.75 * detail,
            unique_hits,
        })
    }

    fn equal_tiles(&self, a: &[u64; TILES], b: &[u64; TILES]) -> usize {
        a[..self.tiles]
            .iter()
            .zip(b)
            .filter(|(a, b)| a == b)
            .count()
    }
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
        assert!(matches!(
            stitcher.add(third),
            AddOutcome::Appended { rows: 40, .. }
        ));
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
        assert!(matches!(stitcher.add(other), AddOutcome::NoOverlap));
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
        // 一条落在采样范围内的固定动画。其余列仍提供位移证据。
        for (index, frame) in [&mut first, &mut second, &mut third].iter_mut().enumerate() {
            let color = if index % 2 == 0 { 255 } else { 0 };
            for y in 0..160 {
                for x in 37..44 {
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
        assert_eq!(stitcher.finish().height, 360);
    }

    #[test]
    fn preserves_even_single_pixel_scroll_steps() {
        let width = 120;
        let bytes = page(width, 300, 31);
        let first = frame_from_page(width, &bytes, 0, 160);
        let tiny = frame_from_page(width, &bytes, 1, 160);
        let next = frame_from_page(width, &bytes, 8, 160);

        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(tiny),
            AddOutcome::Appended { rows: 1, .. }
        ));
        assert!(matches!(
            stitcher.add(next),
            AddOutcome::Appended { rows: 7, .. }
        ));
        assert_eq!(stitcher.finish().bgra, bytes[..(168 * width * 4) as usize]);
    }

    #[test]
    fn recovers_when_the_viewport_returns_to_the_output_overlap() {
        let width = 120;
        let old_page = page(width, 400, 21);
        let new_page = page(width, 400, 22);
        let first = frame_from_page(width, &old_page, 0, 160);
        let skipped = frame_from_page(width, &old_page, 160, 160);
        let changed = frame_from_page(width, &new_page, 100, 160);
        let changed_again = frame_from_page(width, &new_page, 200, 160);
        let aligned = frame_from_page(width, &old_page, 100, 160);

        let mut stitcher = Stitcher::new(first, -1);
        assert_eq!(stitcher.add(skipped), AddOutcome::NoOverlap);
        assert_eq!(stitcher.add(changed), AddOutcome::NoOverlap);
        assert_eq!(stitcher.add(changed_again), AddOutcome::NoOverlap);
        assert!(matches!(
            stitcher.add(aligned),
            AddOutcome::Appended { rows: 100, .. }
        ));
        assert_eq!(
            stitcher.finish().bgra,
            old_page[..(260 * width * 4) as usize]
        );
    }

    #[test]
    fn max_height_truncates_appended_rows() {
        let width = 120;
        let bytes = page(width, 300, 4);
        let first = frame_from_page(width, &bytes, 0, 160);
        let second = frame_from_page(width, &bytes, 100, 160);
        let mut stitcher = Stitcher::new(first, 200);
        match stitcher.add(second) {
            AddOutcome::Appended { rows, at_limit } => {
                assert_eq!(rows, 40);
                assert!(at_limit);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(stitcher.at_limit());
        assert_eq!(stitcher.finish().bgra, bytes[..(200 * width * 4) as usize]);
    }

    #[test]
    fn preserves_one_fixed_header_and_footer() {
        let width = 120;
        let body = page(width, 257, 5);
        let header = page(width, 19, 99);
        let footer = page(width, 23, 98);
        let viewport = |start| {
            let mut frame = frame_from_page(width, &body, start, 120);
            frame.height += 42;
            frame.bgra = [header.as_slice(), &frame.bgra, &footer].concat();
            frame
        };
        let mut stitcher = Stitcher::new(viewport(0), -1);
        for start in [70, 137] {
            assert!(matches!(
                stitcher.add(viewport(start)),
                AddOutcome::Appended { .. }
            ));
        }
        assert_eq!(
            stitcher.finish().bgra,
            [&header[..], &body, &footer].concat()
        );

        let limit = 179;
        let mut capped = Stitcher::new(viewport(0), limit);
        assert_eq!(
            capped.add(viewport(70)),
            AddOutcome::Appended {
                rows: 17,
                at_limit: true
            }
        );
        let body_rows = limit as usize - 19;
        assert_eq!(
            capped.finish().bgra,
            [&header[..], &body[..body_rows * width as usize * 4]].concat()
        );
    }

    #[test]
    fn matches_a_small_text_block_on_a_mostly_blank_page() {
        let width = 240;
        let mut bytes = vec![255; (width * 200 * 4) as usize];
        let ink = page(14, 11, 14);
        for (row, strip) in ink.as_chunks::<{ 14 * 4 }>().0.iter().enumerate() {
            let offset = ((35 + row) * width as usize + 65) * 4;
            bytes[offset..offset + strip.len()].copy_from_slice(strip);
        }
        let first = frame_from_page(width, &bytes, 0, 160);
        let next = frame_from_page(width, &bytes, 10, 160);
        let mut stitcher = Stitcher::new(first, -1);
        assert!(matches!(
            stitcher.add(next),
            AddOutcome::Appended { rows: 10, .. }
        ));
        assert_eq!(stitcher.finish().bgra, bytes[..(170 * width * 4) as usize]);
    }

    #[test]
    fn rejects_backward_motion_and_keeps_the_output_anchor() {
        let width = 120;
        let bytes = page(width, 360, 84);
        let viewport = |start| frame_from_page(width, &bytes, start, 160);
        let mut stitcher = Stitcher::new(viewport(100), -1);
        assert_eq!(stitcher.add(viewport(80)), AddOutcome::Backward);
        assert!(matches!(
            stitcher.add(viewport(120)),
            AddOutcome::Appended { rows: 20, .. }
        ));
        assert_eq!(
            stitcher.finish().bgra,
            frame_from_page(width, &bytes, 100, 180).bgra
        );
    }

    #[test]
    fn rejects_equally_likely_offsets_on_repeated_content() {
        let width = 120;
        let bytes = page(width, 28, 9).repeat(5);
        let mut stitcher = Stitcher::new(frame_from_page(width, &bytes, 0, 98), -1);
        assert_eq!(
            stitcher.add(frame_from_page(width, &bytes, 14, 98)),
            AddOutcome::Ambiguous
        );
        assert_eq!(stitcher.finish().bgra, bytes[..(98 * width * 4) as usize]);
    }

    #[test]
    fn distinguishes_unique_details_from_short_matches_on_repeated_sections() {
        let width = 120;
        let stride = width as usize * 4;
        let mut bytes = page(width, 144, 9).repeat(6);
        // 每段只有一个小区块有所不同，短重叠有可能只看到完全相同的部分。
        for section in 0..6 {
            let detail = page(9, 8, section as u32 + 15);
            for (y, row) in detail.as_chunks::<{ 9 * 4 }>().0.iter().enumerate() {
                let start = (section * 144 + 126 + y) * stride + 38 * 4;
                bytes[start..start + row.len()].copy_from_slice(row);
            }
        }
        let viewport = |start| frame_from_page(width, &bytes, start, 500);
        let mut stitcher = Stitcher::new(viewport(0), -1);
        for (start, rows) in [(170, 170), (330, 160)] {
            assert_eq!(
                stitcher.add(viewport(start)),
                AddOutcome::Appended {
                    rows,
                    at_limit: false
                }
            );
        }
        assert_eq!(stitcher.finish().bgra, bytes[..830 * stride]);
    }

    #[test]
    fn max_height_also_caps_the_first_frame() {
        let width = 120;
        let bytes = page(width, 160, 4);
        let stitcher = Stitcher::new(frame_from_page(width, &bytes, 0, 160), 100);
        assert!(stitcher.at_limit());
        assert_eq!(stitcher.finish().bgra, bytes[..(100 * width * 4) as usize]);
    }
}
