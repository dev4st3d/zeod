//! Terminal pane grid: its shape, track sizes, and which tab fills each cell.

use std::fmt;
use std::ops::{Deref, DerefMut};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

const MAX_TRACKS: usize = 3;
pub(crate) const MAX_CELLS: usize = 4;
const WHOLE: u16 = 1000;
const MIN_TRACK: u16 = 20;
pub(crate) const SHAPES: [(u8, u8); 6] = [(1, 1), (2, 1), (1, 2), (3, 1), (1, 3), (2, 2)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    Column,
    Row,
}

/// Inline storage for up to [`MAX_TRACKS`] track sizes (zero heap allocations).
#[derive(Clone, Copy, Default)]
struct TrackSizes {
    data: [u16; MAX_TRACKS],
    len: u8,
}

impl TrackSizes {
    fn equal(tracks: u8) -> Self {
        let len = (tracks.max(1) as usize).min(MAX_TRACKS);
        let each = WHOLE / len as u16;
        let mut data = [0; MAX_TRACKS];
        data[..len].fill(each);
        data[len - 1] += WHOLE - each * len as u16;
        Self {
            data,
            len: len as u8,
        }
    }
    fn as_slice(&self) -> &[u16] {
        &self.data[..usize::from(self.len)]
    }
    fn as_mut_slice(&mut self) -> &mut [u16] {
        &mut self.data[..usize::from(self.len)]
    }
}

impl Deref for TrackSizes {
    type Target = [u16];
    fn deref(&self) -> &[u16] {
        self.as_slice()
    }
}
impl DerefMut for TrackSizes {
    fn deref_mut(&mut self) -> &mut [u16] {
        self.as_mut_slice()
    }
}
impl PartialEq for TrackSizes {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}
impl Eq for TrackSizes {}
impl fmt::Debug for TrackSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}
impl Serialize for TrackSizes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(s)
    }
}
impl<'de> Deserialize<'de> for TrackSizes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = TrackSizes;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("track sizes")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let (mut data, mut len, mut overflow) = ([0; MAX_TRACKS], 0usize, false);
                while let Some(v) = seq.next_element::<u16>()? {
                    if len < MAX_TRACKS {
                        data[len] = v;
                        len += 1;
                    } else {
                        overflow = true;
                    }
                }
                Ok(if overflow {
                    TrackSizes::default()
                } else {
                    TrackSizes {
                        data,
                        len: len as u8,
                    }
                })
            }
        }
        d.deserialize_seq(Visitor)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TrackFractions {
    data: [f32; MAX_TRACKS],
    len: usize,
}
impl Deref for TrackFractions {
    type Target = [f32];
    fn deref(&self) -> &[f32] {
        &self.data[..self.len]
    }
}

/// Cells are numbered row by row, so a 2×2 grid is `[TL, TR, BL, BR]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TerminalGrid {
    cols: u8,
    rows: u8,
    #[serde(default)]
    col_sizes: TrackSizes,
    #[serde(default)]
    row_sizes: TrackSizes,
}

impl Default for TerminalGrid {
    fn default() -> Self {
        Self::new(1, 1)
    }
}

impl TerminalGrid {
    pub(crate) fn new(cols: u8, rows: u8) -> Self {
        let (cols, rows) = bound_shape(cols, rows);
        Self {
            cols,
            rows,
            col_sizes: TrackSizes::equal(cols),
            row_sizes: TrackSizes::equal(rows),
        }
    }
    pub(crate) fn shape(&self) -> (u8, u8) {
        (self.cols, self.rows)
    }
    pub(crate) fn cell_count(&self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
    }
    pub(crate) fn is_single(&self) -> bool {
        self.cell_count() == 1
    }
    pub(crate) fn col_sizes(&self) -> &[u16] {
        &self.col_sizes
    }
    pub(crate) fn row_sizes(&self) -> &[u16] {
        &self.row_sizes
    }
    pub(crate) fn column_fractions(&self) -> TrackFractions {
        fractions(&self.col_sizes)
    }
    pub(crate) fn row_fractions(&self) -> TrackFractions {
        fractions(&self.row_sizes)
    }

    pub(crate) fn set_shape(&mut self, cols: u8, rows: u8) -> bool {
        let (cols, rows) = bound_shape(cols, rows);
        if (cols, rows) == self.shape() {
            return false;
        }
        if cols != self.cols {
            self.col_sizes = TrackSizes::equal(cols);
        }
        if rows != self.rows {
            self.row_sizes = TrackSizes::equal(rows);
        }
        (self.cols, self.rows) = (cols, rows);
        true
    }

    pub(crate) fn normalize(&mut self) {
        (self.cols, self.rows) = bound_shape(self.cols, self.rows);
        repair_sizes(&mut self.col_sizes, self.cols);
        repair_sizes(&mut self.row_sizes, self.rows);
    }

    pub(crate) fn move_divider(
        &mut self,
        axis: Axis,
        boundary: usize,
        position: f32,
        min_fraction: f32,
    ) -> bool {
        let sizes = match axis {
            Axis::Column => &mut self.col_sizes,
            Axis::Row => &mut self.row_sizes,
        };
        move_boundary(sizes, boundary, position, min_fraction)
    }

    pub(crate) fn nudge_divider(
        &mut self,
        axis: Axis,
        boundary: usize,
        delta: f32,
        min_fraction: f32,
    ) -> bool {
        let sizes = match axis {
            Axis::Column => self.col_sizes.as_slice(),
            Axis::Row => self.row_sizes.as_slice(),
        };
        let current = f32::from(sizes.iter().take(boundary + 1).sum::<u16>()) / f32::from(WHOLE);
        self.move_divider(axis, boundary, current + delta, min_fraction)
    }

    pub(crate) fn equalize(&mut self, axis: Axis) -> bool {
        let (sizes, tracks) = match axis {
            Axis::Column => (&mut self.col_sizes, self.cols),
            Axis::Row => (&mut self.row_sizes, self.rows),
        };
        let equal = TrackSizes::equal(tracks);
        let changed = *sizes != equal;
        *sizes = equal;
        changed
    }

    pub(crate) fn neighbor(&self, cell: usize, direction: Direction) -> Option<usize> {
        let (cols, rows) = (usize::from(self.cols), usize::from(self.rows));
        if cell >= cols * rows {
            return None;
        }
        let (col, row) = (cell % cols, cell / cols);
        match direction {
            Direction::Left => col.checked_sub(1).map(|c| row * cols + c),
            Direction::Right => (col + 1 < cols).then(|| row * cols + col + 1),
            Direction::Up => row.checked_sub(1).map(|r| r * cols + col),
            Direction::Down => (row + 1 < rows).then(|| (row + 1) * cols + col),
        }
    }

    pub(crate) fn cell_at(&self, x: f32, y: f32) -> usize {
        track_at(&self.row_sizes, y) * usize::from(self.cols) + track_at(&self.col_sizes, x)
    }

    pub(crate) fn edge_target(
        &self,
        (x, y): (f32, f32),
        (width, height): (f32, f32),
        sides: SideZones,
        held: Option<DropTarget>,
    ) -> Option<DropTarget> {
        if ![x, y, width, height].iter().all(|v| v.is_finite()) || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let (col, row) = (
            track_at(&self.col_sizes, x / width),
            track_at(&self.row_sizes, y / height),
        );
        let ((left, across), (top, down)) = (
            track_span(&self.col_sizes, col),
            track_span(&self.row_sizes, row),
        );
        let (pane_w, pane_h) = (across * width, down * height);
        let (dx, dy) = (
            x - (left * width + pane_w / 2.0),
            y - (top * height + pane_h / 2.0),
        );
        let (before_x, before_y) = (
            if dx < 0.0 { col } else { col + 1 },
            if dy < 0.0 { row } else { row + 1 },
        );
        let chosen = |axis, before| matches!(held, Some(DropTarget::Edge { axis: ha, before: hb, .. }) if ha == axis && hb == before);
        let depth = |off: f32, ext: f32, h: bool| {
            let band = sides.band(ext);
            (off.abs() - (ext / 2.0 - band) + if h { sides.hold } else { 0.0 }) / band
        };
        let (ax_d, dy_d) = (
            depth(dx, pane_w, chosen(Axis::Column, before_x)),
            depth(dy, pane_h, chosen(Axis::Row, before_y)),
        );
        if ax_d <= 0.0 && dy_d <= 0.0 {
            return None;
        }
        Some(if ax_d >= dy_d {
            DropTarget::Edge {
                axis: Axis::Column,
                before: before_x,
                cross: row,
            }
        } else {
            DropTarget::Edge {
                axis: Axis::Row,
                before: before_y,
                cross: col,
            }
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SideZones {
    pub(crate) fraction: f32,
    pub(crate) min: f32,
    pub(crate) max: f32,
    pub(crate) hold: f32,
}
impl SideZones {
    fn band(self, extent: f32) -> f32 {
        (extent * self.fraction)
            .clamp(self.min, self.max.max(self.min))
            .min(extent * 0.4)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropTarget {
    Pane(usize),
    Edge {
        axis: Axis,
        before: usize,
        cross: usize,
    },
    Layout {
        cols: u8,
        rows: u8,
        cell: usize,
    },
}

/// A layout and the tab in each of its panes, stored inline on the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Arrangement {
    pub(crate) shape: (u8, u8),
    cells: [Option<u64>; MAX_CELLS],
    len: usize,
}

impl Arrangement {
    pub(crate) fn cells(&self) -> &[Option<u64>] {
        &self.cells[..self.len]
    }
    pub(crate) fn pane_of(&self, tab: u64) -> Option<usize> {
        self.cells().iter().position(|c| *c == Some(tab))
    }
}

pub(crate) fn arrange(
    target: DropTarget,
    shape: (u8, u8),
    cells: &[Option<u64>],
    tab: u64,
    tabs: &[u64],
) -> Option<Arrangement> {
    if !tabs.contains(&tab) {
        return None;
    }
    match target {
        DropTarget::Pane(cell) => arrange_pane(shape, cells, cell, tab),
        DropTarget::Layout { cols, rows, cell } if (cols, rows) == shape => {
            arrange_pane(shape, cells, cell, tab)
        }
        DropTarget::Layout { cols, rows, cell } => {
            if !SHAPES.contains(&(cols, rows)) {
                return None;
            }
            let len = usize::from(cols) * usize::from(rows);
            let mut kept = cells.iter().flatten().copied().filter(|id| *id != tab);
            let mut next = [None; MAX_CELLS];
            next[cell.min(len - 1)] = Some(tab);
            for slot in next[..len].iter_mut().filter(|s| s.is_none()) {
                *slot = kept.next();
            }
            reconcile_slice(&mut next[..len], tabs, Some(tab));
            Some(Arrangement {
                shape: (cols, rows),
                cells: next,
                len,
            })
        }
        DropTarget::Edge {
            axis,
            before,
            cross,
        } => arrange_edge(shape, cells, (axis, before, cross), tab, tabs),
    }
}

fn arrange_edge(
    shape: (u8, u8),
    cells: &[Option<u64>],
    (axis, mut before, mut cross): (Axis, usize, usize),
    tab: u64,
    tabs: &[u64],
) -> Option<Arrangement> {
    let (mut old_cols, mut old_rows) = (usize::from(shape.0), usize::from(shape.1));
    if old_cols == 0 || old_rows == 0 || old_cols > MAX_TRACKS || old_rows > MAX_TRACKS {
        return None;
    }
    let mut table = [[None; MAX_TRACKS]; MAX_TRACKS];
    for (r, row) in table.iter_mut().enumerate().take(old_rows) {
        for (c, slot) in row.iter_mut().enumerate().take(old_cols) {
            *slot = cells
                .get(r * old_cols + c)
                .copied()
                .flatten()
                .filter(|id| *id != tab);
        }
    }
    if let Some(from) = cells
        .iter()
        .position(|s| *s == Some(tab))
        .filter(|f| *f < old_cols * old_rows)
    {
        let (row, col) = (from / old_cols, from % old_cols);
        if table[row][..old_cols].iter().all(Option::is_none) {
            for r in row..old_rows - 1 {
                table[r] = table[r + 1];
            }
            old_rows -= 1;
            match axis {
                Axis::Row => before -= usize::from(row < before),
                Axis::Column if cross == row => return None,
                Axis::Column => cross -= usize::from(row < cross),
            }
        }
        if (0..old_rows).all(|r| table[r][col].is_none()) {
            for row in table.iter_mut().take(old_rows) {
                for c in col..old_cols - 1 {
                    row[c] = row[c + 1];
                }
            }
            old_cols -= 1;
            match axis {
                Axis::Column => before -= usize::from(col < before),
                Axis::Row if cross == col => return None,
                Axis::Row => cross -= usize::from(col < cross),
            }
        }
    }
    if old_rows == 0 || old_cols == 0 {
        return None;
    }
    let grown = match axis {
        Axis::Column => (old_cols as u8 + 1, old_rows as u8),
        Axis::Row => (old_cols as u8, old_rows as u8 + 1),
    };
    if !SHAPES.contains(&grown) {
        return None;
    }
    let (cols, rows) = (usize::from(grown.0), usize::from(grown.1));
    let len = cols * rows;
    let (before, cross) = match axis {
        Axis::Column => (before.min(old_cols), cross.min(old_rows - 1)),
        Axis::Row => (before.min(old_rows), cross.min(old_cols - 1)),
    };
    let mut next = [None; MAX_CELLS];
    for r in 0..rows {
        for c in 0..cols {
            let (sr, sc) = match axis {
                Axis::Column if c == before => continue,
                Axis::Column => (r, c - usize::from(c > before)),
                Axis::Row if r == before => continue,
                Axis::Row => (r - usize::from(r > before), c),
            };
            if sr < old_rows && sc < old_cols {
                next[r * cols + c] = table[sr][sc];
            }
        }
    }
    next[match axis {
        Axis::Column => cross * cols + before,
        Axis::Row => before * cols + cross,
    }] = Some(tab);
    reconcile_slice(&mut next[..len], tabs, Some(tab));
    (grown != shape || &next[..len] != cells).then_some(Arrangement {
        shape: grown,
        cells: next,
        len,
    })
}

fn arrange_pane(
    shape: (u8, u8),
    cells: &[Option<u64>],
    cell: usize,
    tab: u64,
) -> Option<Arrangement> {
    let len = cells.len().min(MAX_CELLS);
    let mut next = [None; MAX_CELLS];
    next[..len].copy_from_slice(&cells[..len]);
    place(&mut next[..len], cell, tab).then_some(Arrangement {
        shape,
        cells: next,
        len,
    })
}

fn track_at(sizes: &[u16], at: f32) -> usize {
    let at = (at.clamp(0.0, 1.0) * f32::from(WHOLE)) as u32;
    let mut end = 0;
    for (i, &size) in sizes.iter().enumerate() {
        end += u32::from(size);
        if at < end {
            return i;
        }
    }
    sizes.len().saturating_sub(1)
}

/// Start and length of track `index`, as fractions of its axis.
pub(crate) fn track_span(sizes: &[u16], index: usize) -> (f32, f32) {
    let start: u16 = sizes.iter().take(index).sum();
    (
        f32::from(start) / f32::from(WHOLE),
        f32::from(sizes.get(index).copied().unwrap_or(0)) / f32::from(WHOLE),
    )
}

fn bound_shape(cols: u8, rows: u8) -> (u8, u8) {
    let (mut cols, mut rows) = (
        cols.clamp(1, MAX_TRACKS as u8),
        rows.clamp(1, MAX_TRACKS as u8),
    );
    while usize::from(cols) * usize::from(rows) > MAX_CELLS {
        if cols >= rows {
            cols -= 1;
        } else {
            rows -= 1;
        }
    }
    (cols, rows)
}

fn repair_sizes(sizes: &mut TrackSizes, tracks: u8) {
    let valid = sizes.len() == usize::from(tracks)
        && sizes.iter().all(|&s| s >= MIN_TRACK)
        && sizes.iter().map(|&s| u32::from(s)).sum::<u32>() == u32::from(WHOLE);
    if !valid {
        *sizes = TrackSizes::equal(tracks);
    }
}

fn fractions(sizes: &[u16]) -> TrackFractions {
    let mut data = [0.0; MAX_TRACKS];
    for (dst, &src) in data.iter_mut().zip(sizes) {
        *dst = f32::from(src) / f32::from(WHOLE);
    }
    TrackFractions {
        data,
        len: sizes.len(),
    }
}

fn move_boundary(sizes: &mut [u16], boundary: usize, position: f32, min_fraction: f32) -> bool {
    if !position.is_finite() || boundary + 1 >= sizes.len() {
        return false;
    }
    let before: u16 = sizes[..boundary].iter().sum();
    let pair = sizes[boundary] + sizes[boundary + 1];
    let floor = ((min_fraction.max(0.0) * f32::from(WHOLE)).round() as u16)
        .max(MIN_TRACK)
        .min(pair / 2);
    let wanted = (position * f32::from(WHOLE)).round() as i32 - i32::from(before);
    let first = wanted.clamp(i32::from(floor), i32::from(pair - floor)) as u16;
    if first == sizes[boundary] {
        return false;
    }
    (sizes[boundary], sizes[boundary + 1]) = (first, pair - first);
    true
}

fn reconcile_slice(cells: &mut [Option<u64>], tabs: &[u64], keep: Option<u64>) {
    let (mut seen, mut seen_len) = ([0u64; MAX_CELLS], 0usize);
    for slot in cells.iter_mut() {
        match *slot {
            Some(id) if tabs.contains(&id) && !seen[..seen_len].contains(&id) => {
                if seen_len < MAX_CELLS {
                    seen[seen_len] = id;
                    seen_len += 1;
                }
            }
            _ => *slot = None,
        }
    }
    if let Some(keep) = keep.filter(|id| tabs.contains(id) && !seen[..seen_len].contains(id)) {
        let slot = cells
            .iter()
            .position(Option::is_none)
            .unwrap_or(cells.len().saturating_sub(1));
        if let Some(cell) = cells.get_mut(slot) {
            *cell = Some(keep);
        }
    }
    for &id in tabs {
        if cells.contains(&Some(id)) {
            continue;
        }
        let Some(slot) = cells.iter_mut().find(|s| s.is_none()) else {
            break;
        };
        *slot = Some(id);
    }
}

pub(crate) fn reconcile(cells: &mut Vec<Option<u64>>, len: usize, tabs: &[u64], keep: Option<u64>) {
    cells.resize(len, None);
    reconcile_slice(cells, tabs, keep);
}

pub(crate) fn place(cells: &mut [Option<u64>], cell: usize, tab: u64) -> bool {
    let Some(occupant) = cells.get(cell).copied() else {
        return false;
    };
    if occupant == Some(tab) {
        return false;
    }
    match cells.iter().position(|s| *s == Some(tab)) {
        Some(from) => cells.swap(from, cell),
        None => cells[cell] = Some(tab),
    }
    true
}

pub(crate) fn cycle(cells: &[Option<u64>], current: usize, reverse: bool) -> Option<usize> {
    let n = cells.len();
    (1..n)
        .map(|s| {
            if reverse {
                (current + n - s) % n
            } else {
                (current + s) % n
            }
        })
        .find(|&i| cells[i].is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: (f32, f32) = (1000.0, 600.0);
    const SIDES: SideZones = SideZones {
        fraction: 0.25,
        min: 40.0,
        max: 160.0,
        hold: 16.0,
    };

    #[test]
    fn shape_bounds_dividers_and_normalize_invariants() {
        assert_eq!(bound_shape(0, 0), (1, 1));
        assert_eq!(bound_shape(9, 9), (2, 2));
        for (cols, rows) in SHAPES {
            assert_eq!(bound_shape(cols, rows), (cols, rows));
        }

        let mut grid = TerminalGrid::new(3, 1);
        assert!(grid.move_divider(Axis::Column, 0, 0.2, 0.1));
        assert!(grid.move_divider(Axis::Column, 1, 0.9, 0.1));
        assert_eq!(grid.col_sizes.as_slice(), [200, 700, 100]);
        assert!(!grid.move_divider(Axis::Column, 0, f32::NAN, 0.1));
        assert_eq!(grid.col_sizes.iter().sum::<u16>(), WHOLE);

        let mut broken: TerminalGrid =
            serde_json::from_str(r#"{"cols":3,"rows":3,"col_sizes":[1,2],"row_sizes":[0,1000]}"#)
                .unwrap();
        broken.normalize();
        assert_eq!(broken.shape(), (2, 2));
        assert_eq!(
            (broken.col_sizes.as_slice(), broken.row_sizes.as_slice()),
            ([500, 500].as_slice(), [500, 500].as_slice())
        );
    }

    #[test]
    fn reconcile_place_and_cycle_preserve_focused_tabs() {
        let mut cells = vec![Some(7), Some(1), Some(1), Some(2)];
        reconcile(&mut cells, 4, &[1, 2], Some(2));
        assert_eq!(cells, [None, Some(1), None, Some(2)]);

        let mut cells = vec![Some(1), Some(2), Some(3), Some(4)];
        reconcile(&mut cells, 2, &[1, 2, 3, 4], Some(4));
        assert_eq!(cells, [Some(1), Some(4)]);

        let mut cells = vec![Some(1), Some(2), None];
        assert!(place(&mut cells, 1, 1));
        assert_eq!(cells, [Some(2), Some(1), None]);
        assert!(place(&mut cells, 0, 9));
        assert_eq!(cells, [Some(9), Some(1), None]);

        let cells = [Some(1), None, Some(3), Some(4)];
        assert_eq!(
            (
                cycle(&cells, 0, false),
                cycle(&cells, 0, true),
                cycle(&[Some(1)], 0, false)
            ),
            (Some(2), Some(3), None)
        );
    }

    #[test]
    fn edge_targets_respect_sides_corners_and_hysteresis() {
        let single = TerminalGrid::default();
        let left = Some(DropTarget::Edge {
            axis: Axis::Column,
            before: 0,
            cross: 0,
        });
        let top = Some(DropTarget::Edge {
            axis: Axis::Row,
            before: 0,
            cross: 0,
        });
        assert_eq!(single.edge_target((50.0, 300.0), AREA, SIDES, None), left);
        assert_eq!(single.edge_target((500.0, 300.0), AREA, SIDES, None), None);
        assert_eq!(single.edge_target((100.0, 60.0), AREA, SIDES, None), top);
        assert_eq!(single.edge_target((170.0, 300.0), AREA, SIDES, None), None);
        assert_eq!(single.edge_target((170.0, 300.0), AREA, SIDES, left), left);
        assert_eq!(
            single.edge_target((f32::NAN, 5.0), (100.0, 40.0), SIDES, None),
            None
        );
    }

    #[test]
    fn arrange_handles_splits_moves_layouts_and_invalid_drops() {
        let tabs = [1, 2, 3, 4];
        let right = DropTarget::Edge {
            axis: Axis::Column,
            before: 1,
            cross: 0,
        };
        let split = arrange(right, (1, 1), &[Some(1)], 2, &tabs).unwrap();
        assert_eq!(
            (split.shape, split.cells()),
            ((2, 1), &[Some(1), Some(2)][..])
        );
        assert_eq!(arrange(right, (1, 1), &[Some(1)], 1, &tabs), None);
        assert_eq!(
            arrange(right, (3, 1), &[Some(1), Some(2), Some(3)], 4, &tabs),
            None
        );

        let moved = arrange(
            DropTarget::Edge {
                axis: Axis::Row,
                before: 1,
                cross: 1,
            },
            (2, 1),
            &[Some(1), Some(2)],
            1,
            &[1, 2],
        )
        .unwrap();
        assert_eq!(
            (moved.shape, moved.cells()),
            ((1, 2), &[Some(2), Some(1)][..])
        );

        let layout = arrange(
            DropTarget::Layout {
                cols: 2,
                rows: 1,
                cell: 1,
            },
            (2, 2),
            &[Some(1), Some(2), Some(3), Some(4)],
            4,
            &tabs,
        )
        .unwrap();
        assert_eq!(layout.cells(), [Some(1), Some(4)]);

        let swap = arrange(DropTarget::Pane(1), (2, 1), &[Some(1), Some(2)], 1, &tabs).unwrap();
        assert_eq!(swap.cells(), [Some(2), Some(1)]);
        assert_eq!(
            arrange(DropTarget::Pane(0), (2, 1), &[Some(1), Some(2)], 1, &tabs),
            None
        );
    }
}
