use crate::gpu::{DrawTiming, Gpu, InstanceData, SIDE};
use std::cell::RefCell;
use tiny_skia::{FillRule, LineCap, LineJoin, Mask, PathBuilder, Stroke, StrokeDash, Transform};

const TILE: usize = 64;

type Rect = [f32; 4];

#[derive(Default)]
pub struct Stage {
    pub scale: f32,
    size: [u32; 2],
    clips: Vec<Rect>,
    path: PathBuilder,
    dash: Vec<f32>,
    stops: Vec<(f32, u32)>,
    angle: f32,
    items: Vec<InstanceData>,
    atlas: Vec<u8>,
    cursor: [usize; 3],
}

thread_local! {static STAGE:RefCell<Stage>=RefCell::default();}

pub fn stage<T>(f: impl FnOnce(&mut Stage) -> T) -> T {
    STAGE.with_borrow_mut(f)
}

pub fn rgba(c: u32) -> Rect {
    c.to_be_bytes().map(|b| b as f32 / 255.)
}

#[cfg(test)]
mod tiling_tests {
    use super::*;

    #[test]
    fn an_opaque_path_the_size_of_the_atlas_leaves_room_for_glyphs() {
        let side = SIDE as f32;
        stage(|s| s.begin([SIDE as u32; 2], 1.));
        loom_path_begin();
        loom_path_move(0., 0.);
        loom_path_line(side, 0.);
        loom_path_line(side, side);
        loom_path_line(0., side);
        loom_path_close();
        loom_path_fill(0x142846ff, false);
        stage(|s| {
            let glyph = [8., 8., 10., 10.];
            s.mask(glyph, [1.; 4], &[128; 100]);
            assert_eq!(s.items.len(), 2);
            assert_eq!(s.items[0][0], [0., 0., side, side]);
            assert_eq!(s.items[0][2], rgba(0x142846ff));
            assert_eq!(s.items[1][0], glyph);
            assert_eq!(s.atlas[0], 128);
        });
    }

    #[test]
    fn a_path_larger_than_the_atlas_is_drawn_and_leaves_room_for_text() {
        let mut stage = Stage::default();
        stage.begin([1500, 2100], 1.);
        stage.path.move_to(0., 0.);
        stage.path.line_to(1200., 0.);
        stage.path.line_to(1200., 2000.);
        stage.path.line_to(0., 2000.);
        stage.path.close();
        stage.raster(0xff, FillRule::Winding, None);
        let drawn: f32 = stage.items.iter().map(|item| item[0][2] * item[0][3]).sum();
        assert_eq!(drawn, 1200. * 2000.);
        stage.mask([0., 0., 10., 10.], [1.; 4], &[255; 100]);
        assert_eq!(stage.items.last().unwrap()[0], [0., 0., 10., 10.]);
    }
}

impl Stage {
    pub fn begin(&mut self, size: [u32; 2], scale: f32) {
        self.scale = scale;
        self.size = size;
        self.clips.clear();
        self.clips.push([0., 0., size[0] as f32, size[1] as f32]);
        self.items.clear();
        self.cursor = [0; 3];
        self.stops.clear();
    }
    pub fn draw(&self, gpu: &mut Gpu) -> Option<DrawTiming> {
        gpu.draw(self.size, &self.items, &self.atlas[..self.cursor[2] * SIDE])
    }
    fn clip(&self) -> Rect {
        *self.clips.last().unwrap()
    }
    fn screen(&self, x: f32, y: f32) -> Rect {
        [self.size[0] as f32, self.size[1] as f32, x, y]
    }
    pub fn mask(&mut self, rect: Rect, ink: Rect, data: &[u8]) {
        let [mut x, mut y, bottom] = self.cursor;
        let (w, h) = (rect[2] as usize, rect[3] as usize);
        if w == 0 || h == 0 || w > SIDE || h > SIDE || data.len() != w * h {
            return;
        }
        let [left, top, right, floor] = self.clip();
        if left >= right
            || top >= floor
            || rect[0] >= right
            || rect[1] >= floor
            || rect[0] + rect[2] <= left
            || rect[1] + rect[3] <= top
        {
            return;
        }
        if x + w > SIDE {
            x = 0;
            y = bottom
        }
        if y + h > SIDE {
            return;
        }
        self.cursor = [x + w, y, bottom.max(y + h)];
        if self.atlas.is_empty() {
            self.atlas.resize(SIDE * SIDE, 0)
        }
        for (i, row) in data.chunks_exact(w).enumerate() {
            let start = (y + i) * SIDE + x;
            self.atlas[start..start + w].copy_from_slice(row);
        }
        self.items.push([
            rect,
            self.clip(),
            ink,
            ink,
            [0.; 4],
            [0.; 4],
            [0.; 4],
            self.screen(x as f32, y as f32),
        ]);
    }
    fn raster(&mut self, color: u32, rule: FillRule, stroke: Option<Stroke>) {
        let ink = rgba(self.stops.first().map_or(color, |stop| stop.1));
        self.stops.clear();
        let Some(mut path) = self.path.clone().finish() else {
            return;
        };
        if let Some(style) = stroke {
            if let Some(dash) = &style.dash {
                let Some(parts) = path.dash(dash, self.scale) else {
                    return;
                };
                path = parts;
            }
            let Some(outline) = path.stroke(&style, self.scale) else {
                return;
            };
            path = outline;
        }
        let b = path.bounds();
        let k = self.scale;
        let [l, t, r, bottom] = self.clip();
        let x = (b.left() * k).max(l).floor();
        let y = (b.top() * k).max(t).floor();
        let w = ((b.right() * k).min(r).ceil() - x) as u32;
        let h = ((b.bottom() * k).min(bottom).ceil() - y) as u32;
        if let Some(mut mask) = Mask::new(w, h) {
            mask.fill_path(&path, rule, true, Transform::from_row(k, 0., 0., k, -x, -y));
            if w <= SIDE as u32 && h <= SIDE as u32 {
                self.path_tile([x, y, w as f32, h as f32], ink, mask.data());
            } else {
                self.tiles([x, y], [w as usize, h as usize], ink, mask.data());
            }
        }
    }
    fn path_tile(&mut self, rect: Rect, ink: Rect, data: &[u8]) {
        if data.iter().all(|&coverage| coverage == 255) {
            self.items.push([
                rect,
                self.clip(),
                ink,
                ink,
                [0.; 4],
                [0.; 4],
                [0.; 4],
                self.screen(-1., 0.),
            ]);
        } else if data.iter().any(|&coverage| coverage > 0) {
            self.mask(rect, ink, data);
        }
    }
    fn tiles(&mut self, origin: [f32; 2], size: [usize; 2], ink: Rect, data: &[u8]) {
        for top in (0..size[1]).step_by(TILE) {
            for left in (0..size[0]).step_by(TILE) {
                let w = TILE.min(size[0] - left);
                let h = TILE.min(size[1] - top);
                let tile: Vec<u8> = data
                    .chunks_exact(size[0])
                    .skip(top)
                    .take(h)
                    .flat_map(|row| row[left..left + w].iter().copied())
                    .collect();
                let rect = [origin[0] + left as f32, origin[1] + top as f32, w as f32, h as f32];
                self.path_tile(rect, ink, &tile);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn loom_clip_push(x: f32, y: f32, w: f32, h: f32) {
    stage(|s| {
        let k = s.scale;
        let [l, t, r, b] = s.clip();
        s.clips.push([
            l.max(x * k),
            t.max(y * k),
            r.min((x + w) * k),
            b.min((y + h) * k),
        ])
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_clip_pop() {
    stage(|s| {
        s.clips.pop();
    });
}

#[cfg(test)]
mod culling_tests {
    use super::*;

    #[test]
    fn empty_nested_clips_leave_room_for_the_next_visible_glyph() {
        let side = SIDE as f32;
        let hidden = vec![128; SIDE * SIDE];
        for (x, y) in [(16., 0.), (0., 20.)] {
            stage(|s| s.begin([SIDE as u32; 2], 1.));
            loom_clip_push(0., 0., 16., 16.);
            loom_clip_push(x, y, 16., 16.);
            stage(|s| s.mask([0., 0., side, side], [1.; 4], &hidden));
            loom_clip_pop();
            loom_clip_pop();
            stage(|s| {
                let glyph = [8., 8., 10., 10.];
                s.mask(glyph, [1.; 4], &[255; 100]);
                let drawn: Vec<Rect> = s.items.iter().map(|item| item[0]).collect();
                assert_eq!(drawn, [glyph]);
            });
        }
    }

    #[test]
    fn a_mask_outside_the_clip_takes_no_room_in_the_atlas() {
        let mut stage = Stage::default();
        stage.begin([100, 100], 1.);
        let data = vec![255; SIDE * SIDE];
        let side = SIDE as f32;
        stage.mask([0., 500., side, side], [1.; 4], &data);
        stage.mask([0., 0., 10., 10.], [1.; 4], &data[..100]);
        let drawn: Vec<Rect> = stage.items.iter().map(|item| item[0]).collect();
        assert_eq!(drawn, [[0., 0., 10., 10.]]);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn loom_gradient(angle: f32) {
    stage(|s| {
        s.angle = angle.to_radians();
        s.stops.clear()
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_gradient_stop(at: f32, color: u32) {
    stage(|s| {
        if at.is_finite() && s.stops.len() < 256 {
            s.stops.push((at, color));
        }
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_quad(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    tl: f32,
    tr: f32,
    br: f32,
    bl: f32,
    color: u32,
    border: f32,
    edge: u32,
) {
    stage(|s| {
        let k = s.scale;
        let rect = [x, y, w, h].map(|a| a * k);
        let radii = [tl, tr, br, bl].map(|a| a * k);
        let clip = s.clip();
        let screen = s.screen(-1., 0.);
        let (dx, cos) = s.angle.sin_cos();
        let mut segment = |start: f32, end: f32, first: u32, last: u32| {
            if start >= end || end <= 0. || start >= 1. {
                return;
            }
            s.items.push([
                rect,
                clip,
                rgba(first),
                rgba(last),
                radii,
                rgba(edge),
                [border * k, dx, -cos, start],
                [screen[0], screen[1], screen[2], end],
            ]);
        };
        if s.stops.len() < 2 {
            let ink = s.stops.first().map_or(color, |stop| stop.1);
            let fill = rgba(ink);
            s.items.push([rect, clip, fill, fill, radii, rgba(edge), [border * k, 0., 0., 0.], screen]);
        } else {
            s.stops.sort_by(|a, b| a.0.total_cmp(&b.0));
            let (mut start, mut ink) = s.stops[0];
            segment(0., start, ink, ink);
            for &(end, next) in &s.stops[1..] {
                segment(start, end, ink, next);
                (start, ink) = (end, next);
            }
            segment(start, 1., ink, ink);
        }
        s.stops.clear();
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_begin() {
    stage(|s| {
        s.path.clear();
        s.dash.clear()
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_move(x: f32, y: f32) {
    stage(|s| s.path.move_to(x, y));
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_line(x: f32, y: f32) {
    stage(|s| s.path.line_to(x, y));
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_cubic(ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
    stage(|s| s.path.cubic_to(ax, ay, bx, by, x, y));
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_close() {
    stage(|s| s.path.close());
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_dash(length: f32) {
    stage(|s| s.dash.push(length));
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_fill(color: u32, even_odd: bool) {
    stage(|s| {
        s.raster(
            color,
            if even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            },
            None,
        )
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn loom_path_stroke(color: u32, width: f32, cap: u32, join: u32) {
    stage(|s| {
        let mut lengths = s.dash.clone();
        if lengths.len() % 2 == 1 {
            lengths.extend_from_within(..);
        }
        let style = Stroke {
            width,
            line_cap: [LineCap::Butt, LineCap::Round, LineCap::Square][cap.min(2) as usize],
            line_join: [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel][join.min(2) as usize],
            dash: StrokeDash::new(lengths, 0.),
            ..Default::default()
        };
        s.raster(color, FillRule::Winding, Some(style));
    });
}

#[cfg(test)]
mod dash_tests {
    use super::*;

    #[test]
    fn a_dashed_stroke_leaves_its_gaps_empty() {
        stage(|s| s.begin([100, 40], 1.));
        loom_path_begin();
        loom_path_move(0., 10.);
        loom_path_line(40., 10.);
        loom_path_dash(10.);
        loom_path_stroke(0xff, 4., 0, 0);
        let row = stage(|s| [5, 15, 25].map(|x| s.atlas[SIDE + x]));
        assert_eq!(row, [255, 0, 255]);
    }
}

#[cfg(test)]
mod gradient_tests {
    use super::*;

    #[test]
    fn a_quad_keeps_the_middle_stop_and_consumes_the_gradient() {
        stage(|s| s.begin([202, 51], 1.));
        loom_gradient(90.);
        loom_gradient_stop(0., 0xff0000ff);
        loom_gradient_stop(0.25, 0x00ff00ff);
        loom_gradient_stop(1., 0x0000ffff);
        for _ in 0..2 {
            loom_quad(0., 0., 202., 51., 0., 0., 0., 0., 0xffffffff, 0., 0);
        }
        stage(|s| {
            let [left, right, solid] = &s.items[..] else {
                panic!("expected two gradient segments and one solid quad")
            };
            assert_eq!((left[6][3], left[7][3]), (0., 0.25));
            assert_eq!((right[6][3], right[7][3]), (0.25, 1.));
            assert_eq!((left[2], left[3]), (rgba(0xff0000ff), rgba(0x00ff00ff)));
            assert_eq!((right[2], right[3]), (rgba(0x00ff00ff), rgba(0x0000ffff)));
            assert_eq!((solid[2], solid[3]), ([1.; 4], [1.; 4]));
        });
    }

    #[test]
    fn coincident_stops_split_the_fill_without_clamping_clipped_positions() {
        stage(|s| s.begin([202, 51], 1.));
        loom_gradient(270.);
        for (at, color) in [(-0.5, 0xff0000ff), (0.75, 0x00ff00ff), (0.75, 0x0000ffff), (1.5, 0xffffffff)] {
            loom_gradient_stop(at, color);
        }
        loom_quad(0., 0., 202., 51., 0., 0., 0., 0., 0, 0., 0);
        stage(|s| {
            let [first, second] = &s.items[..] else { panic!("expected two non-empty segments") };
            assert_eq!((first[6][3], first[7][3]), (-0.5, 0.75));
            assert_eq!((second[6][3], second[7][3]), (0.75, 1.5));
            assert_eq!((first[3], second[2]), (rgba(0x00ff00ff), rgba(0x0000ffff)));
        });
    }
}
