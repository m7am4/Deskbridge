// The bridge: both desks drawn to scale. The other computer's screens can be dragged to any side.
use super::paint::{self, Canvas, Font, Rect, buffered, mix, theme};
use super::window::cues_hidden;
use deskbridge_core::control::{Monitor, Side};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const CLASS: PCWSTR = w!("DeskbridgeMap");
pub const WIDTH: f32 = 460.0;
pub const HEIGHT: f32 = 220.0;
const EDGE: f32 = 28.0;
const DECK: f32 = 178.0;
const SPAN: f32 = 94.0;
const TALLEST: f32 = 106.0;
const STACK_GAP: f32 = 36.0;

#[derive(Clone, Default, PartialEq)]
pub struct Scene {
    pub mine: Vec<Monitor>,
    pub theirs: Vec<Monitor>,
    pub name: String,
    pub side: Option<Side>,
    pub mouse_there: bool,
    pub mouse_on: usize, // Which of my screens has the mouse.
    pub connected: bool,
    pub paused: bool,
}

#[derive(Clone, Copy)]
struct Drag {
    from: (f32, f32),
    now: (f32, f32),
}

thread_local! {
    static SCENE: RefCell<Scene> = RefCell::default();
    static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
}

fn side_word(side: Side) -> &'static str {
    match side {
        Side::Left => "on the left",
        Side::Right => "on the right",
        Side::Above => "above",
        Side::Below => "below",
    }
}

pub fn update(h: HWND, scene: Scene) {
    if SCENE.with_borrow(|old| *old == scene) {
        return;
    }
    // For screen readers.
    let text = format!("{} is {}. Use the arrow keys to move it.", scene.name, side_word(scene.side.unwrap_or(Side::Right)));
    super::set_text(h, &text);
    SCENE.set(scene);
    unsafe { let _ = InvalidateRect(Some(h), None, false); }
}

// ---- Where everything goes ----

pub struct Plan {
    pub mine: Vec<Rect>,
    pub theirs: Vec<Rect>,
}

fn around(all: &[Rect]) -> Rect {
    let x = all.iter().map(|r| r.x).fold(f32::MAX, f32::min);
    let y = all.iter().map(|r| r.y).fold(f32::MAX, f32::min);
    let right = all.iter().map(Rect::right).fold(f32::MIN, f32::max);
    let bottom = all.iter().map(Rect::bottom).fold(f32::MIN, f32::max);
    Rect::new(x, y, right - x, bottom - y)
}

// One desk in its own units, with its corner at 0, 0. Screens stand on the ground or on the screen below them.
fn desk(monitors: &[Monitor]) -> Vec<Rect> {
    let generic = [Monitor { left: 0, top: 0, right: 1920, bottom: 1080, dpi: 96 }];
    let monitors = if monitors.is_empty() { &generic[..] } else { monitors };
    let k = 96.0 / monitors[0].dpi.clamp(48, 960) as f32;
    let raw: Vec<Rect> = monitors.iter()
        .map(|m| Rect::new(m.left as f32 * k, m.top as f32 * k, (m.right - m.left) as f32 * k, (m.bottom - m.top) as f32 * k))
        .collect();
    let ground = around(&raw).bottom();
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by(|a, b| raw[*b].bottom().total_cmp(&raw[*a].bottom()));
    let mut placed = raw.clone();
    for (n, &i) in order.iter().enumerate() {
        let floor = order[..n].iter()
            .filter(|&&j| raw[j].y >= raw[i].bottom() - 1.0 && raw[j].x < raw[i].right() - 1.0 && raw[i].x < raw[j].right() - 1.0)
            .map(|&j| placed[j].y)
            .fold(ground, f32::min);
        placed[i].y = floor - raw[i].h;
    }
    let all = around(&placed);
    placed.iter().map(|r| Rect::new(r.x - all.x, r.y - all.y, r.w, r.h)).collect()
}

fn put(desk: &[Rect], size: f32, x: f32, bottom: f32) -> Vec<Rect> {
    let height = around(desk).h;
    let space = if desk.len() > 1 { 2.0 } else { 0.0 };
    desk.iter().map(|r| {
        let (w, h) = ((r.w * size - 2.0 * space).max(3.0), (r.h * size - space).max(3.0));
        let low = bottom - (height - r.bottom()) * size;
        Rect::new(x + r.x * size + space, low - h, w, h)
    }).collect()
}

pub fn plan(mine: &[Monitor], theirs: &[Monitor], side: Side) -> Plan {
    let (a, b) = (desk(mine), desk(theirs));
    let (sa, sb) = (around(&a), around(&b));
    if matches!(side, Side::Left | Side::Right) {
        let size = (TALLEST / sa.h.max(sb.h)).min((WIDTH - 2.0 * EDGE - SPAN) / (sa.w + sb.w));
        let at = |w: f32, left: bool| if left { EDGE } else { WIDTH - EDGE - w * size };
        return Plan {
            mine: put(&a, size, at(sa.w, side == Side::Right), DECK),
            theirs: put(&b, size, at(sb.w, side == Side::Left), DECK),
        };
    }
    let size = ((DECK - 14.0 - STACK_GAP) / (sa.h + sb.h)).min(230.0 / sa.w.max(sb.w));
    let x = |w: f32| 190.0 - w * size / 2.0;
    let up = |low: f32| DECK - low * size - STACK_GAP;
    let (ya, yb) = if side == Side::Above { (DECK, up(sa.h)) } else { (up(sb.h), DECK) };
    Plan { mine: put(&a, size, x(sa.w), ya), theirs: put(&b, size, x(sb.w), yb) }
}

fn nearest(at: (f32, f32)) -> Side {
    let (x, y) = (at.0 / WIDTH - 0.5, at.1 / HEIGHT - 0.5);
    if x.abs() >= y.abs() {
        if x < 0.0 { Side::Left } else { Side::Right }
    } else if y < 0.0 {
        Side::Above
    } else {
        Side::Below
    }
}

// ---- Drawing ----

struct Look {
    line: u32,
    fill: u32,
    on_fill: u32,
    panel: u32,
    text: u32,
}

fn towers(c: &Canvas, rects: &[Rect], lit: Option<usize>, k: &Look) {
    for (i, r) in rects.iter().enumerate() {
        let radius = 5f32.min(r.h / 5.0);
        if lit == Some(i) {
            c.fill_round(*r, radius, k.fill);
            // The mouse pointer
            let size = 1.6f32.min(r.h * 0.4 / 19.6).min(r.w * 0.5 / 12.0);
            let (x, y) = (r.x + r.w / 2.0 - 5.0 * size, r.y + r.h / 2.0 - 7.0 * size);
            let arrow = [(0.0, 0.0), (0.0, 17.0), (4.0, 13.3), (6.8, 19.6), (9.5, 18.4), (6.8, 12.3), (12.0, 12.3)];
            c.shape(&arrow.map(|p| (x + p.0 * size, y + p.1 * size)), k.on_fill);
        } else {
            c.fill_round(r.grow(-0.5), radius, k.panel);
            c.draw_round(r.grow(-1.0), radius, k.line, 2.0);
        }
    }
}

fn numbers(dc: HDC, rects: &[Rect], lit: Option<usize>, k: &Look) {
    if rects.len() < 2 {
        return;
    }
    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|a, b| rects[*a].x.total_cmp(&rects[*b].x).then(rects[*a].y.total_cmp(&rects[*b].y)));
    for (n, i) in order.into_iter().enumerate() {
        let r = rects[i];
        if r.w >= 22.0 && r.h >= 24.0 {
            let place = Rect::new(r.x + 9.0, r.y + 6.0, r.w - 10.0, 18.0).pixels();
            paint::text(dc, Font::Strong, if lit == Some(i) { k.on_fill } else { k.text }, place, DT_LEFT | DT_SINGLELINE, &(n + 1).to_string());
        }
    }
}

// The tower a cable hangs on: the one nearest to that end of the group.
fn end(group: &[Rect], right: bool) -> (f32, f32) {
    let best = group.iter().max_by(|a, b| {
        let far = |r: &Rect| if right { r.right() } else { -r.x };
        far(a).total_cmp(&far(b)).then(b.y.total_cmp(&a.y))
    });
    best.map(|r| (if right { r.right() - 1.0 } else { r.x + 1.0 }, r.y + 2.0)).unwrap_or_default()
}

fn on_curve(a: (f32, f32), c: (f32, f32), b: (f32, f32), t: f32) -> (f32, f32) {
    let at = |a: f32, c: f32, b: f32| (1.0 - t) * (1.0 - t) * a + 2.0 * t * (1.0 - t) * c + t * t * b;
    (at(a.0, c.0, b.0), at(a.1, c.1, b.1))
}

fn bridge_sideways(c: &Canvas, left: &[Rect], right: &[Rect], whole: bool, k: &Look) {
    let (a, b) = (end(left, true), end(right, false));
    // Cables to the edges of the window
    for (tower, edge) in [(end(left, false), 0.0), (end(right, true), WIDTH)] {
        let low = tower.1 + (DECK - 14.0 - tower.1).max(0.0);
        let pull = (tower.0 + (edge - tower.0) * 0.38, tower.1 + (low - tower.1) * 0.8);
        c.curve(tower, pull, (edge, low), k.line, 2.5);
    }
    let span = b.0 - a.0;
    if whole {
        c.line((-4.0, DECK + 2.5), (WIDTH + 4.0, DECK + 2.5), k.line, 5.0);
        let middle = ((a.0 + b.0) / 2.0, DECK * 2.0 - 42.0 - (a.1 + b.1) / 2.0);
        c.curve(a, middle, b, k.line, 2.5);
        let count = (span / 12.0) as i32;
        for i in 1..count {
            let (x, y) = on_curve(a, middle, b, i as f32 / count as f32);
            c.line((x, y), (x, DECK), k.line, 1.2);
        }
        return;
    }
    // Broken: both cables hang down loose and the road has a hole.
    let hole = (span * 0.42).min(110.0);
    let centre = (a.0 + b.0) / 2.0;
    c.line((-4.0, DECK + 2.5), (centre - hole / 2.0, DECK + 2.5), k.line, 5.0);
    c.line((centre + hole / 2.0, DECK + 2.5), (WIDTH + 4.0, DECK + 2.5), k.line, 5.0);
    for (from, way) in [(a, 1.0), (b, -1.0)] {
        let reach = (span * 0.2).min(46.0);
        let drop = (DECK - 12.0 - from.1).max(6.0);
        let tip = (from.0 + way * reach, from.1 + drop);
        c.curve(from, (from.0 + way * reach * 0.9, from.1 + drop * 0.25), tip, k.line, 2.5);
    }
}

fn bridge_stacked(c: &Canvas, upper: &[Rect], lower: &[Rect], whole: bool, k: &Look) {
    let (u, l) = (around(upper), around(lower));
    c.line((-4.0, DECK + 2.5), (WIDTH + 4.0, DECK + 2.5), k.line, 5.0);
    let (top, bottom) = (u.bottom(), l.y);
    for right in [false, true] {
        let (a, b) = (end(upper, right), end(lower, right));
        let a = (a.0, a.1 + 4.0);
        let out = if right { a.0.max(b.0) + 22.0 } else { a.0.min(b.0) - 22.0 };
        let way = if right { 1.0 } else { -1.0 };
        if whole {
            c.curve(a, (out, (a.1 + b.1) / 2.0), b, k.line, 2.5);
        } else {
            c.curve(a, (a.0 + way * 15.0, a.1 + 6.0), (a.0 + way * 12.0, (top + 6.0).min(a.1 + 46.0)), k.line, 2.5);
            c.curve(b, (b.0 + way * 14.0, b.1 - 6.0), (b.0 + way * 20.0, b.1 + 14.0), k.line, 2.5);
        }
    }
    if whole {
        let (from, to) = (u.x.max(l.x), u.right().min(l.right()));
        let count = (((to - from) / 12.0) as i32).max(2);
        for i in 1..count {
            let x = from + (to - from) * i as f32 / count as f32;
            c.line((x, top), (x, bottom), k.line, 1.2);
        }
    }
}

fn draw(h: HWND, dc: HDC) {
    let s = SCENE.with_borrow(Clone::clone);
    let t = theme();
    let faded = s.paused && !t.contrast;
    let tint = |c: u32| if faded { mix(c, t.back, 0.55) } else { c };
    let k = Look { line: tint(t.accent), fill: tint(t.accent), on_fill: t.on_accent, panel: t.panel, text: t.text };
    let drag = DRAG.get();
    let side = drag.map(|d| nearest(d.now)).or(s.side).unwrap_or(Side::Right);
    let p = plan(&s.mine, &s.theirs, side);
    let my_lit = (!s.mouse_there).then_some(s.mouse_on.min(p.mine.len() - 1));
    let their_lit = s.mouse_there.then_some(0);
    {
        let c = Canvas::new(dc);
        match side {
            Side::Right => bridge_sideways(&c, &p.mine, &p.theirs, s.connected, &k),
            Side::Left => bridge_sideways(&c, &p.theirs, &p.mine, s.connected, &k),
            Side::Below => bridge_stacked(&c, &p.mine, &p.theirs, s.connected, &k),
            Side::Above => bridge_stacked(&c, &p.theirs, &p.mine, s.connected, &k),
        }
        towers(&c, &p.mine, my_lit, &k);
        towers(&c, &p.theirs, their_lit, &k);
        if unsafe { GetFocus() } == h && !cues_hidden(h) {
            c.draw_round(around(&p.theirs).grow(5.0), 8.0, t.text, 2.0);
        }
    }
    numbers(dc, &p.mine, my_lit, &k);
    numbers(dc, &p.theirs, their_lit, &k);

    for (group, name) in [(&p.mine, "This PC"), (&p.theirs, s.name.as_str())] {
        let g = around(group);
        let (place, how) = if matches!(side, Side::Left | Side::Right) {
            let half = (g.w / 2.0 + 40.0).min(g.x + g.w / 2.0 - 8.0).min(WIDTH - 8.0 - g.x - g.w / 2.0);
            (Rect::new(g.x + g.w / 2.0 - half, DECK + 14.0, half * 2.0, 22.0), DT_CENTER)
        } else {
            let x = around(&p.mine).right().max(around(&p.theirs).right()) + 30.0;
            (Rect::new(x, g.y + g.h / 2.0 - 11.0, WIDTH - 12.0 - x, 22.0), DT_LEFT)
        };
        paint::text(dc, Font::Strong, t.text, place.pixels(), how | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS, name);
    }

    // The screens under the finger
    if let Some(d) = drag {
        let start = plan(&s.mine, &s.theirs, s.side.unwrap_or(Side::Right)).theirs;
        let moved: Vec<Rect> = start.iter().map(|r| Rect::new(r.x + d.now.0 - d.from.0, r.y + d.now.1 - d.from.1, r.w, r.h)).collect();
        let mut c = Canvas::new(dc);
        c.alpha = 150;
        for r in moved {
            c.fill_round(r, 5.0, t.quiet);
            c.draw_round(r, 5.0, t.text, 1.5);
        }
    }
}

// ---- Mouse and keyboard ----

fn point(lp: LPARAM) -> (f32, f32) {
    let s = paint::scale();
    ((lp.0 & 0xffff) as i16 as f32 / s, (lp.0 >> 16 & 0xffff) as i16 as f32 / s)
}

fn over_theirs(at: (f32, f32)) -> bool {
    SCENE.with_borrow(|s| {
        let p = plan(&s.mine, &s.theirs, s.side.unwrap_or(Side::Right));
        around(&p.theirs).grow(6.0).has(at.0, at.1)
    })
}

pub fn dragging() -> bool {
    DRAG.get().is_some()
}

pub fn cancel_drag(h: HWND) {
    if DRAG.take().is_some() {
        unsafe {
            let _ = ReleaseCapture();
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn choose(h: HWND, side: Side) {
    if let Some(ui) = super::ui() {
        if ui.input.view().side != side {
            ui.input.set_side(side);
        }
    }
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
        if let Ok(main) = GetParent(h) {
            super::window::refresh(main);
        }
    }
}

pub unsafe extern "system" fn map_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                buffered(dc, r, |mem, _| draw(h, mem));
                let _ = EndPaint(h, &ps);
            }
            WM_PRINTCLIENT => {
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                buffered(HDC(wp.0 as *mut _), r, |mem, _| draw(h, mem));
            }
            WM_LBUTTONDOWN => {
                let at = point(lp);
                if over_theirs(at) {
                    let _ = SetFocus(Some(h));
                    SetCapture(h);
                    DRAG.set(Some(Drag { from: at, now: at }));
                }
            }
            WM_MOUSEMOVE => {
                // The button was let go somewhere we did not see.
                if wp.0 & 1 == 0 {
                    cancel_drag(h);
                } else if let Some(d) = DRAG.get() {
                    DRAG.set(Some(Drag { now: point(lp), ..d }));
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
            WM_LBUTTONUP => {
                if let Some(d) = DRAG.take() {
                    let _ = ReleaseCapture();
                    // A plain click moves nothing.
                    let far = (d.now.0 - d.from.0).abs().max((d.now.1 - d.from.1).abs());
                    if far > 4.0 {
                        choose(h, nearest(d.now));
                    } else {
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if DRAG.take().is_some() {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(h, &mut p);
                let s = paint::scale();
                let id = if dragging() || over_theirs((p.x as f32 / s, p.y as f32 / s)) { IDC_SIZEALL } else { IDC_ARROW };
                SetCursor(LoadCursorW(None, id).ok());
                return LRESULT(1);
            }
            WM_GETDLGCODE => return LRESULT(DLGC_WANTARROWS as isize),
            WM_KEYDOWN => {
                let side = match VIRTUAL_KEY(wp.0 as u16) {
                    VK_LEFT => Side::Left,
                    VK_RIGHT => Side::Right,
                    VK_UP => Side::Above,
                    VK_DOWN => Side::Below,
                    _ => return LRESULT(0),
                };
                if !dragging() {
                    choose(h, side);
                }
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                let _ = InvalidateRect(Some(h), None, false);
            }
            WM_UPDATEUISTATE => {
                let _ = InvalidateRect(Some(h), None, false);
                return DefWindowProcW(h, msg, wp, lp);
            }
            WM_DESTROY => {
                DRAG.set(None);
                SCENE.set(Scene::default());
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}

pub fn add(parent: HWND, id: usize) {
    super::add(parent, CLASS, "", id, WS_TABSTOP.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(left: i32, top: i32, w: i32, h: i32) -> Monitor {
        Monitor { left, top, right: left + w, bottom: top + h, dpi: 96 }
    }

    // Whatever the desks look like, everything stays inside the picture and nothing overlaps.
    #[test]
    fn every_desk_fits() {
        let one = vec![screen(0, 0, 1920, 1080)];
        let two = vec![screen(0, 0, 2560, 1440), screen(-1920, 300, 1920, 1080)];
        let stacked = vec![screen(0, 0, 1920, 1080), screen(200, -1080, 1920, 1080)];
        let tall = vec![screen(0, 0, 1080, 1920), screen(1080, 0, 1920, 1080), screen(3000, 0, 3840, 2160)];
        let desks = [vec![], one, two, stacked, tall];
        for mine in &desks {
            for theirs in &desks {
                for side in [Side::Left, Side::Right, Side::Above, Side::Below] {
                    let p = plan(mine, theirs, side);
                    let all: Vec<Rect> = p.mine.iter().chain(&p.theirs).copied().collect();
                    for (i, r) in all.iter().enumerate() {
                        assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= WIDTH && r.bottom() <= DECK + 0.1, "{r:?}");
                        for q in &all[i + 1..] {
                            let apart = r.right() <= q.x + 0.1 || q.right() <= r.x + 0.1 || r.bottom() <= q.y + 0.1 || q.bottom() <= r.y + 0.1;
                            assert!(apart, "{r:?} {q:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dropping_picks_the_nearest_side() {
        assert!(nearest((30.0, 110.0)) == Side::Left);
        assert!(nearest((430.0, 90.0)) == Side::Right);
        assert!(nearest((230.0, 10.0)) == Side::Above);
        assert!(nearest((250.0, 200.0)) == Side::Below);
    }
}
