// Pure shape math, included by both primitive/composite and filter shaders.
// xy is an analytic outward normal; z is signed distance in local px.
// Elliptical and superelliptical corners use a gradient-normalized implicit
// distance (exact on the contour, and everywhere for circular corners).
// Away from noncircular contours the implicit normal approximates the
// distance gradient, just as the distance approximates Euclidean distance.
// These are public SDF techniques, not recovered private Apple shaders.

fn shape_unit(v: vec2f) -> vec2f {
	let size = length(v);
	if size <= 1e-6 {
		return vec2f(0.0);
	}
	return v / size;
}

// A superellipse corner |u|^e + |v|^e = 1 (u = d / r) of radii `r` and
// exponent `e`, at `d` past the corner's center toward its corner (both
// axes positive): xy is the outward normal in that quadrant, z the
// gradient-normalized implicit distance (exact for circles).
fn superellipse_corner(d: vec2f, r: vec2f, e: f32) -> vec3f {
	let u = d / r;
	// Scaling by the larger axis first keeps the powers bounded even well
	// outside the shape and makes that axis's term one, so only the minor
	// axis needs a power: norm = largest * (1 + ratio^e)^(1/e).
	let largest = max(u.x, u.y);
	let ratio = min(u.x, u.y) / largest;
	let minor = exp2((e - 1.0) * log2(ratio));
	let sum = 1.0 + minor * ratio;
	let root = exp2(log2(sum) / e);
	let norm = largest * root;
	// (u / norm)^(e - 1) = (u / largest)^(e - 1) * root / sum.
	let lead = select(vec2f(minor, 1.0), vec2f(1.0, minor), u.x >= u.y);
	let grad = lead * (root / sum) / r;
	let slope = max(length(grad), 1e-6);
	return vec3f(grad / slope, (norm - 1.0) / slope);
}

// (1 - t^e)^(1/e) for each t in [0, 1]: where a unit superellipse corner
// of exponent `e` lies along one axis at `t` along the other (a quarter
// circle's sqrt(1 - t^2) for e <= 2).
fn superellipse_arc(t: vec4f, e: f32) -> vec4f {
	let c = clamp(t, vec4f(0.0), vec4f(1.0));
	if e <= 2.0 {
		return sqrt(max(vec4f(1.0) - c * c, vec4f(0.0)));
	}
	let rest = vec4f(1.0) - exp2(e * log2(max(c, vec4f(1e-20))));
	let root = exp2(log2(max(rest, vec4f(1e-20))) / e);
	return select(root, vec4f(0.0), rest <= vec4f(0.0));
}

// Scalar variant of `superellipse_arc` for single-corner shadow quadrature.
fn superellipse_arc_f32(t: f32, e: f32, inv_e: f32) -> f32 {
	let c = clamp(t, 0.0, 1.0);
	if e <= 2.0 {
		return sqrt(max(1.0 - c * c, 0.0));
	}
	let rest = 1.0 - exp2(e * log2(max(c, 1e-20)));
	let root = exp2(log2(max(rest, 1e-20)) * inv_e);
	return select(root, 0.0, rest <= 0.0);
}

// The radius scale that keeps a superellipse corner of exponent `e` through
// the 45° point of a circular one: (1 - √½) / (1 - 2^(-1/e)), 1 for e <= 2
// (`Radii::apex_scale`). Insets scale by it, so a border keeps its width
// around the curve.
fn apex_scale(e: f32) -> f32 {
	if e <= 2.0 {
		return 1.0;
	}
	return 0.29289322 / (1.0 - exp2(-1.0 / e));
}

fn shape_rrect_sample(p: vec2f, rect: vec4f, r0: vec4f, r1: vec4f, exponent: f32) -> vec3f {
	// `push_shape` (plan.rs), the only writer of shape records, drops
	// empty/nonfinite rectangles and clamps every exponent to 2..8.
	let half_extent = rect.zw * 0.5;
	let q = p - rect.xy - half_extent;
	let side = vec2f(select(-1.0, 1.0, q.x >= 0.0), select(-1.0, 1.0, q.y >= 0.0));
	var r: vec2f;
	if q.x < 0.0 {
		r = select(r1.zw, r0.xy, q.y < 0.0);
	} else {
		r = select(r1.xy, r0.zw, q.y < 0.0);
	}
	r = max(r, vec2f(0.0));
	let edge = abs(q) - half_extent;
	let d = edge + r;
	if all(d > vec2f(0.0)) && all(r > vec2f(1e-6)) {
		let corner = superellipse_corner(d, r, exponent);
		return vec3f(side * corner.xy, corner.z);
	}
	let outside = max(edge, vec2f(0.0));
	let size = length(outside);
	if size > 1e-6 {
		return vec3f(side * outside / size, size);
	}
	if edge.x > edge.y {
		return vec3f(side.x, 0.0, edge.x);
	}
	return vec3f(0.0, side.y, edge.y);
}

// A set's outline: the band `width` px wide just inside the contour, or,
// for a negative `width`, the band -`width` px wide just outside it
// (`width` zero: the interior, unchanged). Its distance is to the nearer of
// the contour and the band's other edge, where the normal turns to face out
// of the band.
fn shape_outline(sample: vec3f, width: f32) -> vec3f {
	if width == 0.0 {
		return sample;
	}
	// A smooth union's blended distance grows slower than a px per px where
	// its shapes' normals oppose (a neck's flanks). The blended normal's
	// length is that slope: dividing by it keeps the band as wide there as
	// along a lone shape.
	let d = sample.z / max(length(sample.xy), 0.1);
	if width < 0.0 {
		// Outside: between the contour (normal into the interior) and the
		// offset contour -`width` px out.
		let outer = d + width;
		if -d > outer {
			return vec3f(-sample.xy, -d);
		}
		return vec3f(sample.xy, outer);
	}
	let inner = -(d + width);
	if inner > d {
		return vec3f(-sample.xy, inner);
	}
	return vec3f(sample.xy, d);
}

// Least smoothness, in local px, of a union where two contours cross at an
// angle: `ShapeSet::MIN_BLEND` (scene.rs).
const SHAPE_MIN_BLEND: f32 = 2.0;

// Polynomial smooth-min (Inigo Quilez). Its gradient blends input gradients;
// using the analytic normals above approximates that gradient for noncircular
// corners. No raster map or four extra SDF evaluations is needed for a lens.
//
// Below SHAPE_MIN_BLEND px of smoothness, the union still rounds the crease
// where two contours cross at an angle, with a smoothness growing from zero
// (contours meeting tangent, so identical shapes stay exactly themselves) to
// SHAPE_MIN_BLEND (crossing at ~20° or more): a hard union of two shapes a
// pixel apart in height or offset otherwise shows a stepped notch that
// crawls as they move. Contours facing each other across a gap or a neck
// (normals opposed) keep the smoothness given, so nothing bridges a gap.
fn shape_smooth_union(a: vec3f, b: vec3f, smoothness: f32) -> vec3f {
	var k = smoothness;
	if k < SHAPE_MIN_BLEND {
		let c = dot(shape_unit(a.xy), shape_unit(b.xy));
		let crossing = clamp((1.0 - c) * 16.0, 0.0, 1.0) * clamp((c + 1.0) * 4.0, 0.0, 1.0);
		k = max(k, SHAPE_MIN_BLEND * crossing);
	}
	if k <= 1e-6 {
		return select(b, a, a.z <= b.z);
	}
	let h = clamp(0.5 + 0.5 * (b.z - a.z) / k, 0.0, 1.0);
	return vec3f(mix(b.xy, a.xy, h), mix(b.z, a.z, h) - k * h * (1.0 - h));
}
