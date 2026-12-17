//! Content a phone's video stream leaves out but its screenshots show.
//!
//! iOS blanks secure views, such as the Lock Screen's passcode keypad, in
//! the `CoreDevice` video stream, while the screenshot service still shows
//! them. The stream and a screenshot are compared cell by cell; each run of
//! cells the stream lacks becomes a rectangle the Viewer paints from the
//! screenshot over the live picture.

use alloc::vec::Vec;

/// Mean luma difference that marks a cell as lacking content. A blanked
/// passcode key differs by 40 to 90; a cell in step with the screenshot by
/// under 5.
pub const STRONG: u8 = 25;

/// Mean luma difference that marks a cell as the soft edge of such content,
/// such as a key's glass rim.
pub const WEAK: u8 = 12;

/// The fewest strong cells a region needs: one passcode key covers about
/// 20 cells of a 30-column grid, while what changed between the screenshot
/// and the frame it is compared with (a passcode dot filling, the clock's
/// minute) covers one or two.
pub const MIN_STRONG: usize = 6;

/// A rectangle of grid cells: columns `c0..c1`, rows `r0..r1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRect {
    pub c0: usize,
    pub r0: usize,
    pub c1: usize,
    pub r1: usize,
}

/// The regions the stream lacks, from each cell's mean luma difference
/// `diff` (row-major, `cols` x `rows`): every 4-connected group of cells at
/// [`WEAK`] or more that holds at least [`MIN_STRONG`] cells at [`STRONG`]
/// or more, as its bounding box grown by one cell and clipped to the grid.
/// None when more than half the cells are strong: the stream and the
/// screenshot show different screens, as when the stream is dark while the
/// Lock Screen's always-on picture shows, and no view is hidden.
pub fn hidden_rects(diff: &[u8], cols: usize, rows: usize) -> Vec<CellRect> {
    if cols == 0 || rows == 0 || diff.len() < cols * rows {
        return Vec::new();
    }
    let strong = diff[..cols * rows].iter().filter(|&&d| d >= STRONG).count();
    if strong * 2 > cols * rows {
        return Vec::new();
    }
    let mut seen = vec![false; cols * rows];
    let mut out = Vec::new();
    for start in 0..cols * rows {
        if seen[start] || diff[start] < WEAK {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![start];
        let (mut strong, mut rect) = (
            0,
            CellRect {
                c0: usize::MAX,
                r0: usize::MAX,
                c1: 0,
                r1: 0,
            },
        );
        while let Some(i) = stack.pop() {
            let (c, r) = (i % cols, i / cols);
            if diff[i] >= STRONG {
                strong += 1;
            }
            rect.c0 = rect.c0.min(c);
            rect.r0 = rect.r0.min(r);
            rect.c1 = rect.c1.max(c + 1);
            rect.r1 = rect.r1.max(r + 1);
            let near = [
                (c > 0).then(|| i - 1),
                (c + 1 < cols).then(|| i + 1),
                (r > 0).then(|| i - cols),
                (r + 1 < rows).then(|| i + cols),
            ];
            for j in near.into_iter().flatten() {
                if !seen[j] && diff[j] >= WEAK {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if strong >= MIN_STRONG {
            out.push(CellRect {
                c0: rect.c0.saturating_sub(1),
                r0: rect.r0.saturating_sub(1),
                c1: (rect.c1 + 1).min(cols),
                r1: (rect.r1 + 1).min(rows),
            });
        }
    }
    out
}

/// Mean luma change between the frames before and after a screenshot that
/// marks a cell as moving.
pub const MOVED: u8 = 6;

/// Each cell's difference between a screenshot and the stream, from its
/// differences with the frame before the screenshot (`before`) and the one
/// after (`after`), and between those two frames (`moved`). A cell the
/// stream blanks stays the same in both frames; one that moves, such as the
/// carrier name scrolling across the Lock Screen's status bar, differs from
/// the screenshot only because the screenshot caught it elsewhere, so it
/// counts as in step.
pub fn still_diff(before: &[u8], after: &[u8], moved: &[u8]) -> Vec<u8> {
    before
        .iter()
        .zip(after)
        .zip(moved)
        .map(|((&b, &a), &m)| if m >= MOVED { 0 } else { b.min(a) })
        .collect()
}

/// Mean luma change that marks a cell of the stream as changed between two
/// looks at it.
pub const SCENE_CELL: u8 = 10;

/// Whether the stream's picture changed enough, between two coarse luma
/// grids of it (`before`, `now`, the same shape), to need a new screenshot:
/// more than one cell in fifty changed. A passcode dot filling or the
/// clock's minute changes a cell or two; the passcode page sliding up
/// changes most of them.
pub fn scene_changed(before: &[u8], now: &[u8]) -> bool {
    if before.len() != now.len() || now.is_empty() {
        return true;
    }
    let changed = before
        .iter()
        .zip(now)
        .filter(|(a, b)| a.abs_diff(**b) > SCENE_CELL)
        .count();
    changed > (now.len() / 50).max(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grid from rows of `#` (strong), `+` (weak) and `.` (in step).
    fn grid(rows: &[&str]) -> (Vec<u8>, usize, usize) {
        let cols = rows[0].len();
        let diff = rows
            .iter()
            .flat_map(|r| {
                r.bytes().map(|b| match b {
                    b'#' => 60,
                    b'+' => 15,
                    _ => 2,
                })
            })
            .collect();
        (diff, cols, rows.len())
    }

    #[test]
    fn finds_each_blanked_key_and_ignores_small_changes() {
        // Measured on an iPhone 15 Pro Max's passcode screen, cut down:
        // two keys, a filled passcode dot and a clock digit.
        let (diff, cols, rows) = grid(&[
            "..#.........",
            "............",
            "......#.....",
            "............",
            ".+##+..+##+.",
            ".####..####.",
            ".####..####.",
            ".+##+..+##+.",
            "............",
        ]);
        assert_eq!(
            hidden_rects(&diff, cols, rows),
            vec![
                CellRect {
                    c0: 0,
                    r0: 3,
                    c1: 6,
                    r1: 9
                },
                CellRect {
                    c0: 6,
                    r0: 3,
                    c1: 12,
                    r1: 9
                },
            ]
        );
    }

    #[test]
    fn a_typed_digit_is_no_new_scene_but_a_new_page_is() {
        let before = vec![40u8; 30 * 65];
        let mut dot = before.clone();
        dot[13 * 30 + 12] = 200;
        dot[13 * 30 + 13] = 120;
        assert!(!scene_changed(&before, &dot));
        let mut page = before.clone();
        for cell in page.iter_mut().skip(22 * 30).take(30 * 30) {
            *cell = 90;
        }
        assert!(scene_changed(&before, &page));
        assert!(scene_changed(&before, &before[1..]));
    }

    #[test]
    fn a_scrolling_carrier_name_is_no_hidden_region() {
        // Measured on the Lock Screen: the status bar's carrier name
        // scrolls, so the screenshot shows it apart from the stream, and
        // the frames before and after the screenshot differ there too.
        let (diff, cols, rows) = grid(&[
            "+++++++++++.+.+.....++++++++++",
            "++####+................+.+..+#",
            "+######.+..................+..",
            "+++++++.++..+..............++.",
            "+#++.++..++.+..............+.+",
            "..............................",
        ]);
        assert_eq!(hidden_rects(&diff, cols, rows).len(), 1);
        let moved: Vec<u8> = diff
            .iter()
            .map(|&d| if d >= STRONG { 30 } else { 0 })
            .collect();
        let still = still_diff(&diff, &diff, &moved);
        assert!(hidden_rects(&still, cols, rows).is_empty());
        // A blanked key stays blank in both frames.
        let key = [60u8; 4];
        assert_eq!(still_diff(&key, &[50; 4], &[2; 4]), vec![50; 4]);
    }

    #[test]
    fn a_stream_in_step_with_its_screenshot_hides_nothing() {
        let (diff, cols, rows) = grid(&["....", "++++", "....", ".+.."]);
        assert!(hidden_rects(&diff, cols, rows).is_empty());
        assert!(hidden_rects(&[], 0, 0).is_empty());
        // A dark stream against the always-on Lock Screen differs
        // everywhere but the Dynamic Island.
        let (diff, cols, rows) = grid(&["###....###", "##########", "##########"]);
        assert!(hidden_rects(&diff, cols, rows).is_empty());
        assert!(hidden_rects(&[60; 3], 2, 2).is_empty());
    }
}
