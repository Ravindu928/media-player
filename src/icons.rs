//! Button icons, drawn as shapes so they look the same on every system.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Previous,
    Play,
    Pause,
    Next,
    Volume,
    Muted,
    Fullscreen,
    Playlist,
    Folder,
    Close,
}

impl Icon {
    /// Draws the icon centred in `rect`, on a 20 by 20 grid times `scale`.
    pub fn paint(self, painter: &Painter, rect: Rect, scale: f32, color: Color32) {
        let origin = rect.center() - vec2(10.0, 10.0) * scale;
        let p = |x: f32, y: f32| -> Pos2 { origin + vec2(x, y) * scale };
        let stroke = Stroke::new(1.8 * scale, color);
        let fill = |points: Vec<Pos2>| {
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        };
        let block = |x0, y0, x1, y1| {
            painter.rect_filled(Rect::from_min_max(p(x0, y0), p(x1, y1)), 1.0, color);
        };
        let line = |points: Vec<Pos2>| {
            painter.add(Shape::line(points, stroke));
        };

        match self {
            Self::Play => fill(vec![p(5.0, 3.0), p(17.0, 10.0), p(5.0, 17.0)]),
            Self::Pause => {
                block(4.5, 3.0, 8.5, 17.0);
                block(11.5, 3.0, 15.5, 17.0);
            }
            Self::Previous => {
                block(3.5, 4.0, 5.5, 16.0);
                fill(vec![p(16.0, 4.0), p(16.0, 16.0), p(6.5, 10.0)]);
            }
            Self::Next => {
                fill(vec![p(4.0, 4.0), p(13.5, 10.0), p(4.0, 16.0)]);
                block(14.5, 4.0, 16.5, 16.0);
            }
            Self::Volume | Self::Muted => {
                block(2.0, 7.5, 5.0, 12.5);
                fill(vec![p(4.5, 7.5), p(9.5, 3.5), p(9.5, 16.5), p(4.5, 12.5)]);
                if self == Self::Muted {
                    line(vec![p(12.5, 7.0), p(18.0, 13.0)]);
                    line(vec![p(18.0, 7.0), p(12.5, 13.0)]);
                } else {
                    for radius in [3.5_f32, 7.0] {
                        let arc = (-4..=4).map(|step| {
                            let angle = step as f32 * std::f32::consts::FRAC_PI_4 / 4.0;
                            p(10.5 + radius * angle.cos(), 10.0 + radius * angle.sin())
                        });
                        line(arc.collect());
                    }
                }
            }
            Self::Fullscreen => {
                for (x, y, dx, dy) in [
                    (3.5, 3.5, 1.0, 1.0),
                    (16.5, 3.5, -1.0, 1.0),
                    (3.5, 16.5, 1.0, -1.0),
                    (16.5, 16.5, -1.0, -1.0),
                ] {
                    line(vec![p(x + 4.5 * dx, y), p(x, y), p(x, y + 4.5 * dy)]);
                }
            }
            Self::Playlist => {
                for y in [5.0, 10.0, 15.0] {
                    line(vec![p(3.0, y), p(17.0, y)]);
                }
            }
            Self::Folder => {
                let body = Rect::from_min_max(p(2.5, 6.5), p(17.5, 16.0));
                painter.rect_stroke(body, 1.0, stroke, StrokeKind::Middle);
                line(vec![p(2.5, 7.0), p(2.5, 4.0), p(8.0, 4.0), p(10.0, 6.5)]);
            }
            Self::Close => {
                line(vec![p(5.0, 5.0), p(15.0, 15.0)]);
                line(vec![p(15.0, 5.0), p(5.0, 15.0)]);
            }
        }
    }
}
