//! Parts of the plane as lists of rectangles that do not overlap.

use crate::gfx::Rect;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Region(pub Vec<Rect>);

impl Region {
    pub fn rect(r: Rect) -> Region {
        Region(if r.w > 0 && r.h > 0 {
            vec![r]
        } else {
            Vec::new()
        })
    }

    pub fn of(rects: &[Rect]) -> Region {
        let mut out = Region::default();
        for r in rects {
            out.add(*r);
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn moved(mut self, dx: i32, dy: i32) -> Region {
        for r in &mut self.0 {
            r.x += dx;
            r.y += dy;
        }
        self
    }

    /// Adds `r`.
    pub fn add(&mut self, r: Rect) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let mut parts = vec![r];
        for old in &self.0 {
            parts = parts.iter().flat_map(|p| cut(p, old)).collect();
            if parts.is_empty() {
                return;
            }
        }
        self.0.extend(parts);
        self.join();
    }

    /// Joins rectangles that make a larger one, where that is cheap to
    /// see: the lists stay short.
    fn join(&mut self) {
        if self.0.len() > 64 {
            return;
        }
        let mut i = 0;
        'outer: while i < self.0.len() {
            for j in i + 1..self.0.len() {
                let (a, b) = (self.0[i], self.0[j]);
                let beside = a.y == b.y && a.h == b.h && (a.x + a.w == b.x || b.x + b.w == a.x);
                let above = a.x == b.x && a.w == b.w && (a.y + a.h == b.y || b.y + b.h == a.y);
                if beside || above {
                    self.0[i] = a.union(&b);
                    self.0.swap_remove(j);
                    i = 0;
                    continue 'outer;
                }
            }
            i += 1;
        }
    }

    pub fn union(&mut self, o: &Region) {
        for r in &o.0 {
            self.add(*r);
        }
    }

    pub fn take(&mut self, r: &Rect) {
        if self.0.iter().any(|a| a.intersect(r).is_some()) {
            self.0 = self.0.iter().flat_map(|a| cut(a, r)).collect();
            self.join();
        }
    }

    pub fn subtract(&mut self, o: &Region) {
        for r in &o.0 {
            self.take(r);
        }
    }

    pub fn within(&self, r: &Rect) -> Region {
        Region(self.0.iter().filter_map(|a| a.intersect(r)).collect())
    }

    pub fn intersect(&self, o: &Region) -> Region {
        let mut out = Vec::new();
        for r in &o.0 {
            out.extend(self.0.iter().filter_map(|a| a.intersect(r)));
        }
        Region(out)
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.0.iter().any(|r| r.contains(x, y))
    }

    pub fn bounds(&self) -> Rect {
        let all = self.0.iter().copied().reduce(|a, b| a.union(&b));
        all.unwrap_or_default()
    }

    /// In rows from the top, as the protocol wants lists of rectangles.
    pub fn sorted(&self) -> Vec<Rect> {
        let mut v = self.0.clone();
        v.sort_by_key(|r| (r.y, r.x));
        v
    }
}

/// What is left of `a` without `b`: up to four parts.
fn cut(a: &Rect, b: &Rect) -> Vec<Rect> {
    let Some(i) = a.intersect(b) else {
        return vec![*a];
    };
    let (ax, ay) = (a.x + a.w, a.y + a.h);
    let (ix, iy) = (i.x + i.w, i.y + i.h);
    [
        Rect::new(a.x, a.y, a.w, i.y - a.y),
        Rect::new(a.x, i.y, i.x - a.x, i.h),
        Rect::new(ix, i.y, ax - ix, i.h),
        Rect::new(a.x, iy, a.w, ay - iy),
    ]
    .into_iter()
    .filter(|r| r.w > 0 && r.h > 0)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(r: &Region) -> i32 {
        r.0.iter().map(|r| r.w * r.h).sum()
    }

    #[test]
    fn union_and_difference() {
        let mut r = Region::rect(Rect::new(0, 0, 10, 10));
        r.add(Rect::new(5, 5, 10, 10));
        assert_eq!(area(&r), 175);
        r.take(&Rect::new(2, 2, 2, 2));
        assert_eq!(area(&r), 171);
        assert!(!r.contains(3, 3) && r.contains(1, 1) && r.contains(14, 14));
        r.take(&Rect::new(-5, -5, 50, 50));
        assert!(r.is_empty());
        let mut r = Region::rect(Rect::new(0, 0, 5, 5));
        r.add(Rect::new(5, 0, 5, 5));
        assert_eq!(r.0, [Rect::new(0, 0, 10, 5)]);
    }
}
