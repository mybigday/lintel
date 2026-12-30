//! When does a Lottie animation look different? Skottie has no public "did this seek change
//! anything" query in skia-safe, so we read it from the JSON once, at load: the frame spans
//! where a keyframed value moves, and the frames where a layer appears or disappears. While the
//! playhead stays outside them (a logo that holds still), the render thread skips the paint and
//! the present, as lottie-web does.
//!
//! Every unclear case counts as a change (time remapping, spatial tangents, both readings of a
//! layer's start time), so an error here costs redraws, never a frozen animation.

use serde_json::Value;

/// Changes on the root timeline (frames).
#[derive(Default)]
pub struct Changes {
    /// Spans `(a, b)`, `a < b`, where some value moves.
    spans: Vec<(f64, f64)>,
    /// Frames where a value jumps (hold keyframes) or a layer appears or disappears.
    points: Vec<f64>,
}

/// Nested precomps deeper than this count as always changing.
const MAX_DEPTH: u32 = 16;

impl Changes {
    /// Everything changes all the time: for an animation we cannot read.
    pub fn always() -> Changes {
        Changes {
            spans: vec![(f64::NEG_INFINITY, f64::INFINITY)],
            points: Vec::new(),
        }
    }

    pub fn from_json(json: &str) -> Changes {
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Changes::always();
        };
        let mut out = Changes::default();
        let assets = root.get("assets").and_then(Value::as_array);
        collect_comp(&root, assets, &Map::IDENTITY, 0, &mut out);
        out
    }

    /// Does the picture at frame `to` differ from the one at frame `from`?
    pub fn between(&self, from: f64, to: f64) -> bool {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        if lo == hi {
            return false;
        }
        self.spans.iter().any(|&(a, b)| a < hi && b > lo)
            || self.points.iter().any(|&p| lo < p && p <= hi)
    }
}

/// Layer time to parent time: `t * scale + offset`, kept within `[lo, hi]`.
#[derive(Clone, Copy)]
struct Map {
    scale: f64,
    offset: f64,
    lo: f64,
    hi: f64,
}

impl Map {
    const IDENTITY: Map = Map {
        scale: 1.0,
        offset: 0.0,
        lo: f64::NEG_INFINITY,
        hi: f64::INFINITY,
    };

    fn then(&self, inner: Map) -> Map {
        Map {
            scale: inner.scale * self.scale,
            offset: inner.offset * self.scale + self.offset,
            lo: (inner.lo * self.scale + self.offset).max(self.lo),
            hi: (inner.hi * self.scale + self.offset).min(self.hi),
        }
    }

    fn span(&self, a: f64, b: f64, out: &mut Changes) {
        let (x, y) = (a * self.scale + self.offset, b * self.scale + self.offset);
        let (x, y) = (x.min(y).max(self.lo), x.max(y).min(self.hi));
        if x < y {
            out.spans.push((x, y));
        }
    }

    fn point(&self, t: f64, out: &mut Changes) {
        let t = t * self.scale + self.offset;
        if t >= self.lo && t <= self.hi {
            out.points.push(t);
        }
    }
}

fn num(v: &Value, key: &str, default: f64) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(default)
}

/// The layers of one composition (the root or a precomp asset), on `map`'s timeline.
fn collect_comp(
    comp: &Value,
    assets: Option<&Vec<Value>>,
    map: &Map,
    depth: u32,
    out: &mut Changes,
) {
    let Some(layers) = comp.get("layers").and_then(Value::as_array) else {
        return;
    };
    if depth > MAX_DEPTH {
        map.span(f64::NEG_INFINITY, f64::INFINITY, out);
        return;
    }
    for layer in layers {
        let ip = num(layer, "ip", f64::NEG_INFINITY);
        let op = num(layer, "op", f64::INFINITY);
        let (st, sr) = (num(layer, "st", 0.0), num(layer, "sr", 1.0));
        // The layer is drawn on [ip, op) of this composition.
        let visible = map.then(Map {
            scale: 1.0,
            offset: 0.0,
            lo: ip,
            hi: op,
        });
        map.point(ip, out);
        map.point(op, out);
        if layer.get("tm").is_some() {
            // Time remapping: the content can move at any time while the layer is visible.
            visible.span(ip, op, out);
            continue;
        }
        // The layer's own keyframes: read them both on the composition timeline and shifted by
        // the layer's start time and stretch (players differ), so neither reading is missed.
        let local = visible.then(Map {
            scale: sr,
            offset: st,
            lo: f64::NEG_INFINITY,
            hi: f64::INFINITY,
        });
        let mut own = Changes::default();
        collect_keyframes(layer, &mut own);
        for &(a, b) in &own.spans {
            visible.span(a, b, out);
            local.span(a, b, out);
        }
        for &p in &own.points {
            visible.point(p, out);
            local.point(p, out);
        }
        // A precomp layer: its composition plays from the layer's start time, stretched.
        if layer.get("ty").and_then(Value::as_u64) == Some(0) {
            let asset = layer.get("refId").and_then(Value::as_str).and_then(|id| {
                assets?
                    .iter()
                    .find(|a| a.get("id").and_then(Value::as_str) == Some(id))
            });
            match asset {
                Some(asset) => collect_comp(asset, assets, &local, depth + 1, out),
                None => visible.span(ip, op, out),
            }
        }
    }
}

/// Every keyframed property under `v`, on the layer's timeline. Precomp contents are not under
/// a layer (they are assets), so this does not cross into them.
fn collect_keyframes(v: &Value, out: &mut Changes) {
    match v {
        Value::Object(o) => {
            if let Some(Value::Array(frames)) = o.get("k") {
                if frames.first().is_some_and(|f| f.get("t").is_some()) {
                    keyframe_changes(frames, out);
                }
            }
            for (key, child) in o {
                // `layers` would be a nested composition; it is not under a layer in practice,
                // and `collect_comp` handles compositions.
                if key != "layers" {
                    collect_keyframes(child, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|i| collect_keyframes(i, out)),
        _ => {}
    }
}

fn keyframe_changes(frames: &[Value], out: &mut Changes) {
    for pair in frames.windows(2) {
        let (k, next) = (&pair[0], &pair[1]);
        let (t0, t1) = (num(k, "t", 0.0), num(next, "t", 0.0));
        let start = k.get("s");
        // The old format gives the end value as `e`; the new one takes the next start value.
        let end = k.get("e").or_else(|| next.get("s"));
        let moves = start != end || has_tangent(k, "to") || has_tangent(k, "ti");
        if !moves {
            continue;
        }
        if num(k, "h", 0.0) == 1.0 {
            out.points.push(t1); // hold: the value jumps at the next keyframe
        } else if t0 < t1 {
            out.spans.push((t0, t1));
        } else {
            out.points.push(t1);
        }
    }
}

/// A spatial tangent that is not zero: the value travels a curve, even between equal ends.
fn has_tangent(k: &Value, key: &str) -> bool {
    k.get(key)
        .and_then(Value::as_array)
        .is_some_and(|t| t.iter().any(|c| c.as_f64().is_some_and(|c| c != 0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_and_moves() {
        let json = r#"{"ip":0,"op":100,"assets":[],"layers":[
          {"ty":4,"ip":0,"op":100,"st":0,"ks":{"o":{"a":1,"k":[
            {"t":10,"s":[0]},{"t":20,"s":[100]},{"t":60,"s":[100]},{"t":70,"s":[0],"h":1},{"t":80,"s":[50]}
          ]}}}]}"#;
        let c = Changes::from_json(json);
        assert!(!c.between(0.0, 9.0));
        assert!(c.between(9.0, 11.0));
        assert!(!c.between(25.0, 55.0)); // 100 held from 20 to 60
        assert!(c.between(59.0, 61.0));
        assert!(!c.between(71.0, 79.0)); // hold keyframe: jumps only at 80
        assert!(c.between(79.0, 80.0));
        assert!(c.between(99.0, 100.0)); // the layer's out point
    }

    #[test]
    fn precomp_offset_and_remap() {
        let json = r#"{"ip":0,"op":100,"assets":[{"id":"p","layers":[
            {"ty":4,"ip":0,"op":100,"st":0,"ks":{"r":{"a":1,"k":[{"t":0,"s":[0]},{"t":10,"s":[90]}]}}}
          ]}],"layers":[
            {"ty":0,"refId":"p","ip":0,"op":100,"st":50},
            {"ty":0,"refId":"p","ip":0,"op":40,"st":0,"tm":{"a":0,"k":3}}
          ]}"#;
        let c = Changes::from_json(json);
        assert!(c.between(51.0, 52.0)); // the precomp plays from 50
        assert!(c.between(20.0, 21.0)); // time remapped layer: always while visible
        assert!(!c.between(70.0, 90.0));
    }
}
