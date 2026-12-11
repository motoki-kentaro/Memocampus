//! Where every control of the settings dialog goes (Issue #105, Slice 2C-3), as a pure function of
//! the dialog's client size, its DPI and the height of a line of its font. Nothing here touches
//! Windows, so every rule is unit-tested.
//!
//! The layout is defined once, in logical units of a 96-DPI screen (`BASE_DPI`), and each position
//! and size is computed from those units and the DPI the dialog has *now*, every time. A layout is
//! never derived from an earlier one (no physical size is ever scaled again), so a DPI that changes
//! and changes back gives exactly the layout it gave before: no rounding error can build up.
//!
//! The values chosen (Windows' own dialog guidelines, in 96-DPI pixels): 11 px margins and 7 px
//! between related controls; a 75 x 23 px push button (here 88 x 25, for "閉じる" / "Close" in a
//! larger message font); a single-line edit one text line plus 8 px high. The list of instances is
//! 230 px wide: a 64-character name is cut, never hidden (its full text is in the details). The
//! initial client area (780 x 520) shows every row of the longest page without scrolling at 100 %;
//! the minimum (640 x 460) still shows them all, with the value columns narrower (a value is never
//! cut off: each is a read-only edit that scrolls).

/// The DPI the logical units are defined for.
pub const BASE_DPI: u32 = 96;
/// A DPI outside this range is not one a monitor reports: it is taken as `BASE_DPI` (a failed or
/// missing DPI query must never collapse or explode the layout).
const DPI_RANGE: std::ops::RangeInclusive<u32> = 48..=1536;

pub const MARGIN: i32 = 11;
pub const GAP: i32 = 7;
pub const LIST_WIDTH: i32 = 230;
pub const BUTTON_WIDTH: i32 = 88;
pub const BUTTON_HEIGHT: i32 = 25;
/// The edit's border and inner padding, around one line of text.
pub const EDIT_PADDING: i32 = 8;
/// Between two rows of a page, and around a page's content.
pub const ROW_GAP: i32 = 6;
pub const PAGE_PADDING: i32 = 9;
/// A page's label column, at most this wide, and never more than a third of the page.
pub const LABEL_WIDTH: i32 = 150;
/// The state column of the list of instances.
pub const STATE_COLUMN: i32 = 96;
/// Slice 2C-4: taller than Slice 2C-3's (780 x 520, 640 x 460) for the line of the draft's state
/// above the buttons and the target's Browse button; wider for the editable values. Slice 2C-6B:
/// the minimum is 40 px taller (630 before) for the Access page's two generation rows, so that page
/// still shows every row at the minimum size at every DPI.
pub const INITIAL_CLIENT: (i32, i32) = (820, 700);
pub const MIN_CLIENT: (i32, i32) = (680, 670);

/// The DPI to lay out for: `raw` when a monitor could report it, else `BASE_DPI`.
pub fn sane_dpi(raw: u32) -> u32 {
    if DPI_RANGE.contains(&raw) {
        raw
    } else {
        BASE_DPI
    }
}

/// `logical` 96-DPI pixels at `dpi`, rounded to the nearest pixel (halves away from zero).
pub fn scale(logical: i32, dpi: u32) -> i32 {
    let dpi = i64::from(sane_dpi(dpi));
    let base = i64::from(BASE_DPI);
    let product = i64::from(logical) * dpi;
    let rounded = if product >= 0 {
        (product + base / 2) / base
    } else {
        (product - base / 2) / base
    };
    rounded as i32
}

/// A control's place, in its parent's client coordinates. Never negative in size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            x,
            y,
            w: w.max(0),
            h: h.max(0),
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    /// Whether the two overlap (touching edges do not).
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Whether `inner` lies wholly inside this one.
    pub fn contains(&self, inner: &Rect) -> bool {
        inner.x >= self.x
            && inner.y >= self.y
            && inner.right() <= self.right()
            && inner.bottom() <= self.bottom()
    }
}

/// The dialog's own controls: the list of instances with its label and, under it, Add and the
/// taking back of an added instance; the tab control; the line of the draft's state; and the bottom
/// line (the overall status, then OK, Cancel and Apply at the bottom right, in Windows' order).
/// `close` is Cancel: the button that closes the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub list_label: Rect,
    pub list: Rect,
    pub add: Rect,
    pub discard: Rect,
    pub recover: Rect,
    pub tab: Rect,
    pub notice: Rect,
    pub status: Rect,
    pub ok: Rect,
    pub close: Rect,
    pub apply: Rect,
}

/// The height of a single-line read-only edit for a font whose line is `line_px` high.
pub fn edit_height(line_px: i32, dpi: u32) -> i32 {
    line_px.max(1) + scale(EDIT_PADDING, dpi)
}

/// The client size the dialog starts with, and the least it may be resized to, at `dpi`.
pub fn initial_client(dpi: u32) -> (i32, i32) {
    (scale(INITIAL_CLIENT.0, dpi), scale(INITIAL_CLIENT.1, dpi))
}

pub fn min_client(dpi: u32) -> (i32, i32) {
    (scale(MIN_CLIENT.0, dpi), scale(MIN_CLIENT.1, dpi))
}

/// The least window size Windows lets the user drag to: the dialog's minimum (`wanted`, a window
/// size), but never more than the monitor's work area (review round 1, S2C3-06: a minimum larger
/// than the screen would push Close off it). With no work area known, `wanted`. Never negative.
pub fn min_track(wanted: (i32, i32), work: Option<Rect>) -> (i32, i32) {
    let (w, h) = (wanted.0.max(0), wanted.1.max(0));
    match work {
        Some(area) => (w.min(area.w), h.min(area.h)),
        None => (w, h),
    }
}

/// A window of `size` centred in the work area `area` (which may start at negative coordinates: a
/// monitor left of or above the primary one), never larger than it and never starting outside it.
pub fn centered(size: (i32, i32), area: Rect) -> Rect {
    let (w, h) = (size.0.max(0).min(area.w), size.1.max(0).min(area.h));
    Rect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h)
}

/// The dialog's frame for a client area of `width` x `height` at `dpi`. A client area smaller than
/// the minimum (a small work area, or while Windows resizes it) shrinks the controls, never to a
/// negative size; Cancel (`close`) keeps its size and stays inside the client area first of all (it
/// closes the dialog, whatever else cannot be shown then).
pub fn frame(width: i32, height: i32, dpi: u32, line_px: i32) -> Frame {
    let s = |logical| scale(logical, dpi);
    let (margin, gap) = (s(MARGIN), s(GAP));
    let (button_w, button_h) = (s(BUTTON_WIDTH), s(BUTTON_HEIGHT));
    let bar = button_h.max(edit_height(line_px, dpi));
    let bottom = height - margin;
    let button_y = (bottom - button_h).max(0);
    let apply_x = width - margin - button_w;
    let close_x = apply_x - gap - button_w;
    let ok_x = close_x - gap - button_w;
    let close = Rect::new(
        close_x.min(width - button_w).max(0),
        button_y,
        button_w,
        button_h,
    );
    let apply = Rect::new(apply_x.max(0), button_y, button_w, button_h);
    let ok = Rect::new(ok_x.max(0), button_y, button_w, button_h);
    let status_h = edit_height(line_px, dpi);
    let status = Rect::new(
        margin,
        bottom - bar + (bar - status_h) / 2,
        ok.x - gap - margin,
        status_h,
    );
    let notice = Rect::new(
        margin,
        bottom - bar - gap - status_h,
        width - 2 * margin,
        status_h,
    );
    let body_bottom = notice.y - gap;
    let list_w = s(LIST_WIDTH).min((width - 2 * margin - gap) / 2);
    let label_h = line_px.max(1);
    let list_label = Rect::new(margin, margin, list_w, label_h);
    let list_top = margin + label_h + s(3);
    let half = ((list_w - gap) / 2).max(0);
    let recover_y = body_bottom - button_h;
    let buttons_y = recover_y - gap - button_h;
    let add = Rect::new(margin, buttons_y, half, button_h);
    let discard = Rect::new(
        margin + half + gap,
        buttons_y,
        list_w - half - gap,
        button_h,
    );
    let recover = Rect::new(margin, recover_y, list_w, button_h);
    let list = Rect::new(margin, list_top, list_w, buttons_y - gap - list_top);
    let tab_x = margin + list_w + gap;
    let tab = Rect::new(tab_x, margin, width - margin - tab_x, body_bottom - margin);
    Frame {
        list_label,
        list,
        add,
        discard,
        recover,
        tab,
        notice,
        status,
        ok,
        close,
        apply,
    }
}

/// One row of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// The titles of the two value columns ("saved" / "applied").
    Header,
    /// Three compact administration buttons across the page.
    Actions,
    /// A label and one value.
    Single,
    /// A label and two values: the draft's (or the saved one) and the one in effect.
    Dual,
    /// `Dual`, with a push button under its first value (Slice 2C-4: the target's Browse).
    DualButton,
    /// `Dual`, each value `lines` lines high (Slice 2C-4: the Host names, one per line).
    TallDual(u8),
    /// A text over the whole width, `lines` lines high.
    Note(u8),
}

/// Where one row's controls go: its label (or a note), its values (`None` where it has none), and
/// its button (a `DualButton` row's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRects {
    pub label: Rect,
    pub values: [Option<Rect>; 2],
    pub button: Option<Rect>,
}

/// The rows of a page laid out top-down inside `display` (the tab control's page area). Each row
/// gets the same height whatever the page's height: a page never stretches its rows apart.
pub fn page(display: Rect, dpi: u32, line_px: i32, rows: &[RowKind]) -> Vec<RowRects> {
    let s = |logical| scale(logical, dpi);
    let pad = s(PAGE_PADDING);
    let inner_x = display.x + pad;
    let inner_w = (display.w - 2 * pad).max(0);
    let label_w = s(LABEL_WIDTH).min(inner_w / 3);
    let gap = s(GAP);
    let value_x = inner_x + label_w + gap;
    let value_w = (inner_x + inner_w - value_x).max(0);
    let half_w = ((value_w - gap) / 2).max(0);
    let edit_h = edit_height(line_px, dpi);
    let line = line_px.max(1);
    let mut y = display.y + pad;
    let button_h = s(BUTTON_HEIGHT);
    let mut out = Vec::with_capacity(rows.len());
    for kind in rows {
        let dual = |h: i32| {
            [
                Some(Rect::new(value_x, y, half_w, h)),
                Some(Rect::new(value_x + half_w + gap, y, half_w, h)),
            ]
        };
        let beside = Rect::new(inner_x, y + (edit_h - line) / 2, label_w, line);
        let (label, values, button, height) = match *kind {
            RowKind::Actions => {
                let part = ((inner_w - 3 * gap) / 4).max(0);
                (
                    Rect::new(inner_x, y, part, button_h),
                    [
                        Some(Rect::new(inner_x + part + gap, y, part, button_h)),
                        Some(Rect::new(inner_x + 2 * (part + gap), y, part, button_h)),
                    ],
                    Some(Rect::new(inner_x + 3 * (part + gap), y, part, button_h)),
                    button_h,
                )
            }
            RowKind::Header => (
                Rect::new(inner_x, y, label_w, line),
                [
                    Some(Rect::new(value_x, y, half_w, line)),
                    Some(Rect::new(value_x + half_w + gap, y, half_w, line)),
                ],
                None,
                line,
            ),
            RowKind::Single => (
                beside,
                [Some(Rect::new(value_x, y, value_w, edit_h)), None],
                None,
                edit_h,
            ),
            RowKind::Dual => (beside, dual(edit_h), None, edit_h),
            RowKind::DualButton => {
                let button = Rect::new(
                    value_x,
                    y + edit_h + s(ROW_GAP),
                    s(BUTTON_WIDTH).min(half_w),
                    button_h,
                );
                (
                    beside,
                    dual(edit_h),
                    Some(button),
                    edit_h + s(ROW_GAP) + button_h,
                )
            }
            RowKind::TallDual(lines) => {
                let h = line * i32::from(lines.max(1)) + s(EDIT_PADDING);
                (beside, dual(h), None, h)
            }
            RowKind::Note(lines) => {
                let h = line * i32::from(lines.max(1));
                (Rect::new(inner_x, y, inner_w, h), [None, None], None, h)
            }
        };
        out.push(RowRects {
            label,
            values,
            button,
        });
        y += height + s(ROW_GAP);
    }
    out
}

/// The height a page's rows need (padding included), to check that the minimum size shows them.
pub fn page_height(dpi: u32, line_px: i32, rows: &[RowKind]) -> i32 {
    let laid = page(Rect::new(0, 0, 10_000, 10_000), dpi, line_px, rows);
    let bottom = laid
        .iter()
        .flat_map(|row| {
            std::iter::once(row.label)
                .chain(row.values.iter().flatten().copied())
                .chain(row.button)
        })
        .map(|rect| rect.bottom())
        .max()
        .unwrap_or(0);
    bottom + scale(PAGE_PADDING, dpi)
}

/// Whether an Access confirmation can be carried out at this layout (review round 2, R2-01): the
/// page area and the note's width are real, the note's text was measured (`note_measured`), every
/// row fits the page area, and the actions row's execute button (`rows[actions]`'s label) lies
/// wholly inside it with a real size. Anything not known is "does not fit" (fail closed).
pub fn confirm_fits(
    display: Rect,
    dpi: u32,
    line_px: i32,
    rows: &[RowKind],
    actions: usize,
    note_measured: bool,
) -> bool {
    let note_width = display.w - 2 * scale(PAGE_PADDING, dpi);
    if !note_measured || display.w <= 0 || display.h <= 0 || note_width <= 0 || line_px <= 0 {
        return false;
    }
    if page_height(dpi, line_px, rows) > display.h {
        return false;
    }
    let laid = page(display, dpi, line_px, rows);
    laid.get(actions).is_some_and(|row| {
        let button = row.label;
        button.w > 0
            && button.h > 0
            && button.x >= display.x
            && button.y >= display.y
            && button.right() <= display.right()
            && button.bottom() <= display.bottom()
    })
}

/// The width of the list's name column: what the state column and a vertical scroll bar leave.
pub fn name_column(list_client_w: i32, dpi: u32, scroll_bar: i32) -> (i32, i32) {
    let state = scale(STATE_COLUMN, dpi);
    let name = (list_client_w - state - scroll_bar.max(0)).max(scale(40, dpi));
    (name, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPIS: [u32; 4] = [96, 120, 144, 192];

    /// A message font's line at `dpi` (Segoe UI 9 pt is 15 px at 96 DPI; Yu Gothic UI 16 px).
    fn line(dpi: u32) -> i32 {
        scale(16, dpi)
    }

    /// A tab control's page area inside its rect: the row of tabs above, a border around. The real
    /// one comes from `TCM_ADJUSTRECT`; this one is larger than any theme's, so a check that the
    /// rows fit in it holds for the real one too.
    fn display(tab: Rect, dpi: u32) -> Rect {
        let header = line(dpi) + scale(14, dpi);
        let border = scale(4, dpi);
        Rect::new(border, header, tab.w - 2 * border, tab.h - header - border)
    }

    fn all(frame: &Frame) -> [Rect; 11] {
        [
            frame.list_label,
            frame.list,
            frame.add,
            frame.discard,
            frame.recover,
            frame.tab,
            frame.notice,
            frame.status,
            frame.ok,
            frame.close,
            frame.apply,
        ]
    }

    /// The longest page in rows (the dialog's own pages are checked in `dialog_model`): General,
    /// with the target's Browse button under its draft value (Slice 2C-4).
    const LONGEST: [RowKind; 10] = [
        RowKind::Header,
        RowKind::Dual,
        RowKind::Dual,
        RowKind::DualButton,
        RowKind::Dual,
        RowKind::Single,
        RowKind::Single,
        RowKind::Single,
        RowKind::Single,
        RowKind::Single,
    ];

    #[test]
    fn logical_units_scale_to_each_dpi_and_a_dpi_no_monitor_reports_is_96() {
        assert_eq!(scale(11, 96), 11);
        assert_eq!(scale(11, 120), 14); // 13.75
        assert_eq!(scale(11, 144), 17); // 16.5, away from zero
        assert_eq!(scale(11, 192), 22);
        assert_eq!(scale(-11, 144), -17);
        for raw in [0, 1, 47, 1537, u32::MAX] {
            assert_eq!(sane_dpi(raw), BASE_DPI, "{raw}");
            assert_eq!(scale(780, raw), 780, "{raw}");
        }
        for dpi in DPIS {
            assert_eq!(sane_dpi(dpi), dpi);
        }
        assert_eq!(initial_client(192), (1640, 1400));
        assert_eq!(min_client(144), (1020, 1005));
        assert_eq!(min_client(0), MIN_CLIENT);
    }

    #[test]
    fn at_every_dpi_the_controls_fit_the_client_area_and_never_overlap() {
        for dpi in DPIS {
            for (w, h) in [
                initial_client(dpi),
                min_client(dpi),
                (scale(1400, dpi), scale(900, dpi)),
            ] {
                let f = frame(w, h, dpi, line(dpi));
                let client = Rect::new(0, 0, w, h);
                for (i, a) in all(&f).iter().enumerate() {
                    assert!(client.contains(a), "{dpi} {w}x{h}: {a:?}");
                    assert!(a.w > 0 && a.h > 0, "{dpi} {w}x{h}: {a:?}");
                    for b in &all(&f)[i + 1..] {
                        assert!(!a.overlaps(b), "{dpi} {w}x{h}: {a:?} {b:?}");
                    }
                }
                // OK, Cancel and Apply at the bottom right, in that order, inside the margins.
                let (m, g) = (scale(MARGIN, dpi), scale(GAP, dpi));
                assert_eq!(f.apply.right(), w - m);
                assert_eq!(f.close.right(), f.apply.x - g);
                assert_eq!(f.ok.right(), f.close.x - g);
                for button in [f.ok, f.close, f.apply] {
                    assert_eq!(button.bottom(), h - m);
                    assert_eq!(
                        (button.w, button.h),
                        (scale(BUTTON_WIDTH, dpi), scale(BUTTON_HEIGHT, dpi))
                    );
                }
                // The list keeps its width; the tab control takes what is left.
                assert_eq!(f.list.w, scale(LIST_WIDTH, dpi));
                assert_eq!(f.tab.right(), w - m);
                // The status line gets the width the buttons leave; the draft's line the whole
                // width, above them and below the list and the pages.
                assert_eq!(f.status.right(), f.ok.x - g);
                assert_eq!((f.notice.x, f.notice.right()), (m, w - m));
                assert!(f.notice.bottom() < f.status.y && f.notice.bottom() < f.ok.y);
                assert!(f.tab.bottom() < f.notice.y && f.add.bottom() < f.notice.y);
                // Add and discard share a row; orphan recovery gets the full list width below.
                assert_eq!(f.add.x, f.list.x);
                assert_eq!(f.discard.x, f.add.right() + g);
                assert_eq!(f.recover.x, f.list.x);
                assert_eq!(f.recover.right(), f.list.right());
                assert_eq!(f.recover.y, f.discard.bottom() + g);
                assert!(f.list.bottom() < f.add.y);
                assert!(f.add.w >= scale(BUTTON_WIDTH, dpi), "{dpi}: {:?}", f.add);
            }
        }
    }

    #[test]
    fn at_the_minimum_size_every_row_of_the_longest_page_is_shown() {
        for dpi in DPIS {
            let (w, h) = min_client(dpi);
            let f = frame(w, h, dpi, line(dpi));
            let area = display(f.tab, dpi);
            assert!(
                page_height(dpi, line(dpi), &LONGEST) <= area.h,
                "{dpi}: {} > {}",
                page_height(dpi, line(dpi), &LONGEST),
                area.h
            );
            let rows = page(area, dpi, line(dpi), &LONGEST);
            for row in &rows {
                assert!(area.contains(&row.label), "{dpi}: {row:?}");
                for value in row.values.iter().flatten() {
                    assert!(area.contains(value), "{dpi}: {row:?}");
                    assert!(value.w >= scale(80, dpi), "{dpi}: a value stays usable");
                    assert!(!value.overlaps(&row.label), "{dpi}: {row:?}");
                }
                if let Some(button) = row.button {
                    assert!(area.contains(&button), "{dpi}: {row:?}");
                    assert_eq!(button.h, scale(BUTTON_HEIGHT, dpi));
                    for value in row.values.iter().flatten() {
                        assert!(!button.overlaps(value), "{dpi}: {row:?}");
                    }
                }
            }
            // The Browse button sits under the draft's value, and the next row under it.
            let target = rows[3];
            let button = target.button.expect("the target's Browse");
            assert_eq!(button.x, target.values[0].unwrap().x);
            assert!(button.y >= target.values[0].unwrap().bottom());
            assert!(
                rows[4].label.y > button.bottom() && rows[4].values[0].unwrap().y > button.bottom()
            );
            // Current Access tab: the status action, help/confirmation notes, Host row, and six
            // approval detail lines. It is deliberately checked at 12 rows (review round 1).
            let access = [
                RowKind::Header,
                RowKind::Actions,
                RowKind::Note(4),
                RowKind::TallDual(4),
                RowKind::Single,
                RowKind::Note(4),
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
            ];
            let access_rows = page(area, dpi, line(dpi), &access);
            assert_eq!(access_rows.len(), 12);
            assert!(area.contains(&access_rows[1].label), "{dpi}: action row");
            assert!(area.contains(&access_rows[2].label), "{dpi}: help note");
            assert!(access_rows[2].label.y >= access_rows[1].label.bottom());
            assert!(page_height(dpi, line(dpi), &access) > 0);
            let tall = access_rows[3];
            for value in tall.values.iter().flatten() {
                assert_eq!(value.h, 4 * line(dpi) + scale(EDIT_PADDING, dpi));
            }
        }
    }

    #[test]
    fn a_resize_moves_and_widens_only_what_follows_the_edges() {
        let dpi = 120;
        let small = frame(scale(700, dpi), scale(480, dpi), dpi, line(dpi));
        let large = frame(scale(1200, dpi), scale(800, dpi), dpi, line(dpi));
        assert_eq!(small.list_label, large.list_label);
        assert_eq!(
            (small.list.x, small.list.y, small.list.w),
            (large.list.x, large.list.y, large.list.w)
        );
        assert!(large.list.h > small.list.h);
        assert!(large.tab.w > small.tab.w && large.tab.h > small.tab.h);
        assert_eq!(small.close.w, large.close.w);
        assert!(large.close.x > small.close.x && large.close.y > small.close.y);
        // A row keeps its height on a taller page: rows never stretch apart.
        let rows = [RowKind::Single, RowKind::Single];
        let short = page(Rect::new(0, 0, 400, 200), dpi, line(dpi), &rows);
        let tall = page(Rect::new(0, 0, 400, 900), dpi, line(dpi), &rows);
        assert_eq!(short, tall);
    }

    #[test]
    fn the_layout_depends_only_on_the_size_and_dpi_it_is_given_so_dpi_round_trips_do_not_drift() {
        // 96 -> 144 -> 192 -> 96: the client size a DPI change gives is the scaled initial size, as
        // the OS suggests it; the layout of the last step is the first one, exactly.
        let mut seen = Vec::new();
        for dpi in [96, 144, 192, 120, 96] {
            let (w, h) = initial_client(dpi);
            seen.push((dpi, frame(w, h, dpi, line(dpi))));
        }
        assert_eq!(seen[0].1, seen[4].1);
        // Twice the DPI is twice the layout (to the pixel, give or take the halving of an odd gap).
        let (one, two) = (seen[0].1, seen[2].1);
        for (a, b) in all(&one).iter().zip(all(&two).iter()) {
            for (x, y) in [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)] {
                assert!((2 * x - y).abs() <= 1, "{a:?} {b:?}");
            }
        }
        let rows = &LONGEST;
        let p96 = page(display(one.tab, 96), 96, line(96), rows);
        let p192 = page(display(two.tab, 192), 192, line(192), rows);
        for (a, b) in p96.iter().zip(p192.iter()) {
            assert!((2 * a.label.y - b.label.y).abs() <= 1, "{a:?} {b:?}");
            assert!((2 * a.label.h - b.label.h).abs() <= 1, "{a:?} {b:?}");
        }
    }

    #[test]
    fn a_tiny_or_broken_client_area_gives_no_negative_size() {
        for (w, h) in [(0, 0), (1, 1), (50, 40), (-10, -10)] {
            for dpi in [0, 96, 192] {
                let f = frame(w, h, dpi, line(dpi));
                for rect in all(&f) {
                    assert!(rect.w >= 0 && rect.h >= 0, "{w}x{h} {dpi}: {rect:?}");
                }
                for row in page(f.tab, dpi, 0, &LONGEST) {
                    assert!(row.label.w >= 0 && row.label.h >= 0);
                    for value in row.values.iter().flatten() {
                        assert!(value.w >= 0 && value.h >= 0);
                    }
                }
            }
        }
    }

    /// The non-client frame of a resizable dialog at `dpi` (caption and borders, roughly): enough to
    /// turn a client size into a window size in these tests.
    fn window_of(client: (i32, i32), dpi: u32) -> (i32, i32) {
        (client.0 + scale(16, dpi), client.1 + scale(39, dpi))
    }

    /// Review round 1 (S2C3-06): small work areas at high DPI. The minimum is never larger than the
    /// work area, the window is placed inside it (a monitor at negative coordinates too), and in
    /// the client area that is left Close is whole and inside it, and nothing has a negative size.
    #[test]
    fn on_a_small_work_area_the_minimum_fits_it_and_close_stays_reachable() {
        // (work area, DPI): 1366 x 768 at 150 %, 1920 x 1080 at 225 %, a tiny one, a monitor left
        // of and above the primary one; the taskbar takes 40 logical pixels.
        let cases = [
            (Rect::new(0, 0, 1366, 768 - scale(40, 144)), 144),
            (Rect::new(0, 0, 1920, 1080 - scale(40, 216)), 216),
            (Rect::new(0, 0, 640, 400), 192),
            (Rect::new(-1366, -200, 1366, 728), 144),
            (Rect::new(-3840, 0, 1920, 1040), 96),
        ];
        for (area, dpi) in cases {
            let wanted = window_of(min_client(dpi), dpi);
            let (min_w, min_h) = min_track(wanted, Some(area));
            assert!(min_w <= area.w && min_h <= area.h, "{area:?} {dpi}");
            assert_eq!((min_w, min_h), (wanted.0.min(area.w), wanted.1.min(area.h)));
            let placed = centered(window_of(initial_client(dpi), dpi), area);
            assert!(area.contains(&placed), "{area:?} {dpi}: {placed:?}");
            // The client area of the smallest window allowed there.
            let client = (min_w - scale(16, dpi), min_h - scale(39, dpi));
            let f = frame(client.0, client.1, dpi, scale(16, dpi));
            let inside = Rect::new(0, 0, client.0, client.1);
            assert!(inside.contains(&f.close), "{area:?} {dpi}: {f:?}");
            assert_eq!(
                (f.close.w, f.close.h),
                (scale(BUTTON_WIDTH, dpi), scale(BUTTON_HEIGHT, dpi))
            );
            for rect in all(&f) {
                assert!(rect.w >= 0 && rect.h >= 0, "{area:?} {dpi}: {rect:?}");
            }
        }
        // With no work area known, the dialog's own minimum.
        assert_eq!(min_track((800, 600), None), (800, 600));
        assert_eq!(min_track((-5, -5), None), (0, 0));
        // A DPI change gives the new DPI's minimum, never the old one's.
        let area = Some(Rect::new(0, 0, 3840, 2120));
        assert_eq!(
            min_track(window_of(min_client(192), 192), area),
            window_of(min_client(192), 192)
        );
        assert_eq!(
            min_track(window_of(min_client(96), 96), area),
            window_of(min_client(96), 96)
        );
        // Close stays inside even a client area narrower than itself plus its margins, and inside
        // one that holds it but not the other two buttons beside it.
        let f = frame(60, 20, 96, 16);
        assert!((f.close.x, f.close.y) == (0, 0));
        for width in [88, 100, 150, 200] {
            let f = frame(width, 300, 96, 16);
            assert!(f.close.x >= 0 && f.close.right() <= width, "{width}: {f:?}");
        }
    }

    /// Review round 1 (S2C3-05): a note of more lines still fits the minimum page at every DPI.
    #[test]
    fn notes_of_their_measured_height_still_fit_the_minimum_page() {
        for dpi in DPIS {
            let (w, h) = min_client(dpi);
            let f = frame(w, h, dpi, line(dpi));
            let area = display(f.tab, dpi);
            for lines in [3, 4, 8] {
                let access = [
                    RowKind::Header,
                    RowKind::Actions,
                    RowKind::Note(lines),
                    RowKind::TallDual(4),
                    RowKind::Single,
                    RowKind::Note(4),
                    RowKind::Single,
                    RowKind::Single,
                    RowKind::Single,
                    RowKind::Single,
                    RowKind::Single,
                    RowKind::Single,
                ];
                let rows = page(area, dpi, line(dpi), &access);
                assert_eq!(rows.len(), 12, "{dpi} {lines}");
                assert_eq!(rows[2].label.h, line(dpi) * i32::from(lines));
                assert!(
                    rows[2].label.y >= rows[1].label.bottom(),
                    "never overlapped"
                );
                // The action is never moved by confirmation text. If the full page cannot fit,
                // the product disables Execute until the window grows; Close remains in Frame.
                assert!(area.contains(&rows[1].label), "{dpi} {lines}");
                assert!(page_height(dpi, line(dpi), &access) > 0);
                let f = frame(w, h, dpi, line(dpi));
                assert!(Rect::new(0, 0, w, h).contains(&f.close));
            }
        }
    }

    /// Review round 2 (R2-01): a confirmation is carried out only at a layout known to show its
    /// whole page: an unmeasured note, a page area or note width of zero or less, a page taller
    /// than its area, or a missing actions row all say "does not fit".
    #[test]
    fn a_confirmation_fits_only_a_measured_page_area_that_shows_every_row() {
        let access = |note: u8| {
            [
                RowKind::Header,
                RowKind::Actions,
                RowKind::Note(note),
                RowKind::TallDual(4),
                RowKind::Single,
                RowKind::Note(4),
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
                RowKind::Single,
            ]
        };
        for dpi in DPIS {
            let rows = access(3);
            let tall = page_height(dpi, line(dpi), &rows);
            let roomy = Rect::new(4, 30, scale(700, dpi), tall + 10);
            assert!(confirm_fits(roomy, dpi, line(dpi), &rows, 1, true), "{dpi}");
            // Not measured: never.
            assert!(!confirm_fits(roomy, dpi, line(dpi), &rows, 1, false));
            // One pixel short of the page's height.
            let short = Rect::new(4, 30, roomy.w, tall - 1);
            assert!(!confirm_fits(short, dpi, line(dpi), &rows, 1, true));
            // A longer note in the same area no longer fits.
            assert!(!confirm_fits(roomy, dpi, line(dpi), &access(30), 1, true));
            // A note width of zero or less (the page narrower than its padding), whatever the
            // height; and an area of no size at all.
            let pad = scale(PAGE_PADDING, dpi);
            for w in [2 * pad, 2 * pad - 1, 0] {
                let narrow = Rect::new(4, 30, w, 10_000);
                assert!(
                    !confirm_fits(narrow, dpi, line(dpi), &rows, 1, true),
                    "{dpi} {w}"
                );
            }
            let none = Rect::new(4, 30, 0, 0);
            assert!(!confirm_fits(none, dpi, line(dpi), &rows, 1, true));
            // No line height, or no actions row.
            assert!(!confirm_fits(roomy, dpi, 0, &rows, 1, true));
            assert!(!confirm_fits(roomy, dpi, line(dpi), &rows, 99, true));
        }
    }

    #[test]
    fn the_name_column_takes_what_the_state_column_and_scroll_bar_leave() {
        assert_eq!(name_column(230, 96, 17), (230 - 96 - 17, 96));
        assert_eq!(name_column(460, 192, 34), (460 - 192 - 34, 192));
        // Never collapsed.
        assert_eq!(name_column(10, 96, 17).0, 40);
    }
}
