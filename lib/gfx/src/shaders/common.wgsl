// Shared declarations for the primitive and composite pipelines.
// Loops are `while` with hand-stepped counters, not `for`: Naga writes a WGSL
// `for` as a gated MSL loop that hangs legacy AMD Metal drivers (OCLP Macs).
// Shaded colors are sRGB-encoded and premultiplied; gradient records can
// interpolate in linear light and/or with straight alpha before shading.
//
// `SAMPLING` is replaced when the module is built: `center` for
// single-sample targets, `sample` under MSAA, where the edge-coverage
// varyings are evaluated (and shaded) per sample. The module ends with
// path_stored.wgsl or path_inline.wgsl (see `path_cov`).

// Most UI draws clip to rounded rectangles only. The pathless pipelines set
// both false so retained-path coverage and ShapeSet clips compile out; the
// planner picks them only when no such record can reach the shader.
override RETAINED_PATHS: bool = true;
override SHAPE_CLIPS: bool = true;

struct Globals {
	origin: vec2f, // logical px at the target's top-left texel
	size: vec2f,   // target extent, device px
	scale: f32,    // device px per logical px
	edge: f32,     // edge ramp slope per device px (see `edge_cov`)
	viewport: vec2f, // device px from the drawable's top-left to the content viewport
};

struct Prim {
	quad: vec4f,
	rect: vec4f,
	r0: vec4f, // tl.xy tr.xy
	r1: vec4f, // br.xy bl.xy
	p0: vec4f,
	p1: vec4f,
	color: vec4f,
	kind: u32,
	paint: u32,
	clip: u32,
	extra: u32,
};

struct Comp {
	m: mat4x4f,
	quad: vec4f,
	src: vec4f,
	shape: vec4f,
	sr0: vec4f,
	sr1: vec4f,
	mask: vec4f,
	params: vec4f, // opacity, mode, bitcast u32 clip index (NONE if absent), mask or sampling mode
	extra: vec4f,  // used-extent ratio xy, mask stop index, mask stop count
};

const NONE: u32 = 0xffffffffu;

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var<storage, read> prims: array<Prim>;
@group(0) @binding(2) var<storage, read> comps: array<Comp>;
@group(0) @binding(3) var<storage, read> data: array<vec4f>;
@group(0) @binding(4) var mono_atlas: texture_2d_array<f32>;
@group(0) @binding(5) var color_atlas: texture_2d_array<f32>;
@group(0) @binding(6) var lin: sampler;
@group(1) @binding(0) var tex: texture_2d<f32>;

fn nearest_texel(p: vec2f, dims: vec2f) -> vec4f {
	let texel = clamp(floor(p), vec2f(0.0), dims - vec2f(1.0));
	return textureLoad(tex, vec2i(texel), 0);
}

// The finest level that is not magnified, as Chrome and Skia choose:
// rounding to the nearer level stretches a half-size level over up to
// 1.4 times its pixels. The two steps are in original texels.
fn image_lod(dx: vec2f, dy: vec2f) -> f32 {
	return floor(log2(max(max(length(dx), length(dy)), 1.0)));
}

// Explicit level selection works even inside non-uniform primitive/clip
// branches, and keeps the GL backend on a single texture/sampler pairing.
fn sample_image(uv: vec2f, mode: f32, duvdx: vec2f, duvdy: vec2f) -> vec4f {
	if mode == 1.0 {
		let dims = vec2f(textureDimensions(tex));
		return nearest_texel(uv * dims, dims);
	}
	var lod = 0.0;
	if mode == 2.0 {
		let dims = vec2f(textureDimensions(tex));
		lod = image_lod(duvdx * dims, duvdy * dims);
	}
	return textureSampleLevel(tex, lin, uv, lod);
}

// Surface logical px -> clip space.
fn to_ndc(p: vec2f) -> vec2f {
	let d = (p - g.origin) * g.scale;
	return vec2f(d.x / g.size.x * 2.0 - 1.0, 1.0 - d.y / g.size.y * 2.0);
}

// Signed distance to an ellipse centered at the origin, for p in the first
// quadrant (Quilez's gradient-normalized approximation, exact for circles).
fn ellipse_sd(p: vec2f, r: vec2f) -> f32 {
	if abs(r.x - r.y) < 1e-3 {
		return length(p) - r.x;
	}
	let k0 = length(p / r);
	let k1 = length(p / (r * r));
	if k1 < 1e-6 {
		return -min(r.x, r.y);
	}
	return k0 * (k0 - 1.0) / k1;
}

// Signed distance (logical px) to a rect with per-corner elliptical radii,
// its corners superellipses of exponent `n` (2 or less: elliptical).
fn rrect_sd(p: vec2f, rect: vec4f, r0: vec4f, r1: vec4f, n: f32) -> f32 {
	let h = rect.zw * 0.5;
	let q = p - rect.xy - h;
	var r: vec2f;
	if q.x < 0.0 {
		r = select(r1.zw, r0.xy, q.y < 0.0);
	} else {
		r = select(r1.xy, r0.zw, q.y < 0.0);
	}
	let a = abs(q);
	let d = a - h + r;
	if d.x > 0.0 && d.y > 0.0 && r.x > 0.0 && r.y > 0.0 {
		if n > 2.0 {
			return superellipse_corner(d, r, n).z;
		}
		return ellipse_sd(d, r);
	}
	let e = a - h;
	return length(max(e, vec2f(0.0))) + min(max(e.x, e.y), 0.0);
}

// Coverage of the shaded point (a pixel, or a sample under MSAA) at signed
// distance `d` (device px) inside (< 0) or outside an edge: a ramp
// 1 / g.edge device px wide centered on the edge, a step with
// anti-aliasing off.
fn edge_cov(d: f32) -> f32 {
	return clamp(0.5 - d * g.edge, 0.0, 1.0);
}

// Anti-aliased coverage of a rounded rect at device resolution.
fn rrect_cov(p: vec2f, rect: vec4f, r0: vec4f, r1: vec4f, e: f32) -> f32 {
	return edge_cov(rrect_sd(p, rect, r0, r1, e) * g.scale);
}

// Abramowitz-Stegun 7.1.26, max abs error ~1.5e-7.
fn erf_approx(x: f32) -> f32 {
	let a = abs(x);
	let t = 1.0 / (1.0 + 0.3275911 * a);
	let poly = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t
		+ 0.254829592) * t;
	return sign(x) * (1.0 - poly * exp(-a * a));
}

// Standard normal CDF of x / sigma, for inv_s = 1 / (sigma * sqrt(2)).
fn phi(x: f32, inv_s: f32) -> f32 {
	return 0.5 + 0.5 * erf_approx(x * inv_s);
}

fn cross2(a: vec2f, b: vec2f) -> f32 {
	return a.x * b.y - a.y * b.x;
}

// Change in winding where the edge a-b crosses the finite ray from the
// reference (the origin of a, b and ray) to the fragment. Half-open endpoint
// tests count a shared contour vertex exactly once.
fn edge_crossing(a: vec2f, b: vec2f, ray: vec2f) -> i32 {
	let na = cross2(ray, a);
	let nb = cross2(ray, b);
	if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
		let t = cross2(a, b - a) / (nb - na);
		if t > 0.0 && t <= 1.0 {
			return select(1, -1, nb > na);
		}
	}
	return 0;
}

// Division-free crossing test using precomputed `det = cross2(a, b - a)`.
fn edge_crossing_det(a: vec2f, b: vec2f, det: f32, ray: vec2f) -> i32 {
	let na = cross2(ray, a);
	let nb = cross2(ray, b);
	if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
		let d = nb - na;
		if (d > 0.0 && det > 0.0 && det <= d) || (d < 0.0 && det < 0.0 && det >= d) {
			return select(1, -1, nb > na);
		}
	}
	return 0;
}

fn path_inside(winding: i32, evenodd: bool) -> f32 {
	return select(select(0.0, 1.0, winding != 0), f32(abs(winding) % 2), evenodd);
}

// Cast before indexing: FXC lowers a dynamic float4 lookup to a dot
// product, which flushes the bits of small row indices to zero.
fn path_edge(list: u32, i: u32, stored: bool) -> vec4f {
	let indices = bitcast<vec4u>(path_row(list + i / 4u, stored));
	return path_row(indices[i % 4u], stored);
}

// Displacement to the pixel center for a crisp path, including under MSAA.
fn path_snap(p: vec2f, scale: f32) -> vec2f {
	return g.origin + (floor((p - g.origin) * scale) + 0.5) / scale - p;
}

// One sample, using just the edges that can cross the ray inside its cell.
fn path_sample(record: vec4f, initial: i32, local: vec2f, stored: bool, evenodd: bool) -> f32 {
	let list = bitcast<u32>(record.x);
	let count = min(u32(record.y), MAX_BIN_EDGES);
	let reference = record.zw;
	let ray = local - reference;
	var winding = initial;
	var i = 0u;
	while (i < count) {
		let e = path_edge(list, i, stored);
		winding += edge_crossing(e.xy - reference, e.zw - reference, ray);
		i += 1u;
	}
	return path_inside(winding, evenodd);
}

// A 4 px bin too dense for one list has a grid covering the bin and a
// one-pixel sampling border. Look up the cell of each sample instead of
// duplicating an entire pixel's neighborhood in every subpixel cell.
fn path_samples(first: u32, split: u32, size: f32, local: vec2f, radius: f32, stored: bool, evenodd: bool) -> f32 {
	let cell_size = size * 1.5 / f32(split);
	let center = local + vec2f(size * 0.25);
	let samples = select(1u, 16u, radius > 0.0);
	var coverage = 0.0;
	var i = 0u;
	while (i < samples) {
		let offset = (vec2f(f32(i % 4u), f32(i / 4u)) * 0.5 - 0.75) * radius;
		let point = center + offset;
		let cell = min(vec2u(max(floor(point / cell_size), vec2f(0.0))), vec2u(split - 1u));
		let at = first + 2u * (cell.y * split + cell.x);
		let record = path_row(at, stored);
		let initial = i32(path_row(at + 1u, stored).x);
		coverage += path_sample(record, initial, point - vec2f(cell) * cell_size, stored, evenodd);
		i += 1u;
	}
	return coverage / f32(samples);
}

// Fixed-size spatial bins bound fragment work to nearby geometry. Empty
// interior bins require no edge reads at all. Near edges, integrate winding
// rather than distance: intersecting/overlapping contours have no fake seams.
// A crowded bin is split into k x k sub-bins (record [first sub-bin, 0, 0, 0],
// [0, k, 0, 0]), a crowded sub-bin again, at most MAX_BIN_SPLITS levels; no
// bin holds more than MAX_BIN_EDGES edges:
// The last split indexes each sample directly. Else one pass finds the
// nearest edge and the winding at the fragment; only a fragment within
// reach of an edge goes over them again for its 4x4 supersample.
// A path's rows follow its two header rows in `data`, or lie in the
// renderer's path store when the header names a row there (`info.w`):
// `path_row` reads either, from the file that follows every module built on
// this one (path_stored.wgsl, or path_inline.wgsl on a device without the
// store's binding, where no header names one).
fn path_cov(base: u32, p: vec2f, scale: f32) -> f32 {
	let grid = data[base];
	let info = data[base + 1u];
	let cell = vec2i(floor((p - grid.xy) / grid.z));
	if any(cell < vec2i(0)) || cell.x >= i32(grid.w) || cell.y >= i32(info.x) {
		return 0.0;
	}
	let stored_at = bitcast<u32>(info.w);
	let stored = stored_at != 0u;
	let rows = select(base, stored_at, stored);
	var at = rows + 2u + 2u * (u32(cell.y) * u32(grid.w) + u32(cell.x));
	var local = p - grid.xy - vec2f(cell) * grid.z;
	var size = grid.z;
	let evenodd = info.y > 0.5;
	var depth = 0u;
	while (depth < MAX_BIN_SPLITS) {
		let split = u32(path_row(at + 1u, stored).y);
		if split == 0u {
			break;
		}
		let first = bitcast<u32>(path_row(at, stored).x);
		if depth + 1u == MAX_BIN_SPLITS {
			var radius = 0.5 / (scale * g.edge);
			if info.z < 0.5 {
				local += path_snap(p, scale);
				radius = 0.0;
			}
			return path_samples(first, split, size, local, radius, stored, evenodd);
		}
		size /= f32(split);
		let sub = min(vec2u(max(floor(local / size), vec2f(0.0))), vec2u(split - 1u));
		at = first + 2u * (sub.y * split + sub.x);
		local -= vec2f(sub) * size;
		depth += 1u;
	}
	let record = path_row(at, stored);
	let initial = i32(path_row(at + 1u, stored).x);
	if record.y == 0.0 {
		return path_inside(initial, evenodd);
	}
	if info.z < 0.5 {
		return path_sample(record, initial, local + path_snap(p, scale), stored, evenodd);
	}
	let list = bitcast<u32>(record.x);
	let count = min(u32(record.y), MAX_BIN_EDGES);
	let reference = record.zw;
	let radius = 0.5 / (scale * g.edge);
	let ray = local - reference;
	var winding = initial;
	var distance2 = 1e30;
	var i = 0u;
	var indices = vec4u(0u);
	while (i < count) {
		if (i & 3u) == 0u {
			indices = bitcast<vec4u>(path_row(list + (i >> 2u), stored));
		}
		let e = path_row(indices[i & 3u], stored);
		let delta = e.zw - e.xy;
		let t = clamp(dot(local - e.xy, delta) / max(dot(delta, delta), 1e-30), 0.0, 1.0);
		let d = local - (e.xy + t * delta);
		distance2 = min(distance2, dot(d, d));
		winding += edge_crossing(e.xy - reference, e.zw - reference, ray);
		i += 1u;
	}
	if distance2 > 2.0 * radius * radius {
		return path_inside(winding, evenodd);
	}
	// The supersample, eight samples (two rows) per pass over the edges:
	// fewer live accumulators than all sixteen at once. The sample offsets
	// stay vectors: with a local array of rays here, Direct3D on WARP (FXC)
	// removed the device.
	var coverage = 0.0;
	let xs = (vec4f(0.0, 1.0, 2.0, 3.0) * 0.5 - 0.75) * radius;
	let r_center = local - reference;
	let bound_r = 0.76 * radius;
	var row = 0u;
	while (row < 4u) {
		let y0 = (f32(row) * 0.5 - 0.75) * radius;
		let y1 = (f32(row + 1u) * 0.5 - 0.75) * radius;
		var w0 = vec4i(initial);
		var w1 = vec4i(initial);
		var i = 0u;
		var indices = vec4u(0u);
		while (i < count) {
			if (i & 3u) == 0u {
				indices = bitcast<vec4u>(path_row(list + (i >> 2u), stored));
			}
			let e = path_row(indices[i & 3u], stored);
			let a = e.xy - reference;
			let b = e.zw - reference;
			let na0 = cross2(r_center, a);
			let nb0 = cross2(r_center, b);
			let ma = bound_r * (abs(a.x) + abs(a.y)) + 1e-5;
			let mb = bound_r * (abs(b.x) + abs(b.y)) + 1e-5;
			if (na0 > ma && nb0 > mb) || (na0 < -ma && nb0 < -mb) {
				i += 1u;
				continue;
			}
			let det = cross2(a, b - a);
			if na0 < -ma && nb0 > mb && det > 0.0 && det <= (nb0 - mb) - (na0 + ma) {
				w0 -= vec4i(1);
				w1 -= vec4i(1);
				i += 1u;
				continue;
			}
			if na0 > ma && nb0 < -mb && det < 0.0 && det >= (nb0 + mb) - (na0 - ma) {
				w0 += vec4i(1);
				w1 += vec4i(1);
				i += 1u;
				continue;
			}
			w0 += vec4i(
				edge_crossing_det(a, b, det, local + vec2f(xs.x, y0) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.y, y0) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.z, y0) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.w, y0) - reference),
			);
			w1 += vec4i(
				edge_crossing_det(a, b, det, local + vec2f(xs.x, y1) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.y, y1) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.z, y1) - reference),
				edge_crossing_det(a, b, det, local + vec2f(xs.w, y1) - reference),
			);
			i += 1u;
		}
		coverage += path_inside(w0.x, evenodd) + path_inside(w0.y, evenodd)
			+ path_inside(w0.z, evenodd) + path_inside(w0.w, evenodd)
			+ path_inside(w1.x, evenodd) + path_inside(w1.y, evenodd)
			+ path_inside(w1.z, evenodd) + path_inside(w1.w, evenodd);
		row += 2u;
	}
	return coverage / 16.0;
}

// Mixed rounded-rect/ShapeSet clip chain, innermost first. A rounded
// rect's record row is (kind, parent, index, corner exponent). Parents are
// earlier records: a link that does not point back, or a chain past
// MAX_CLIP_DEPTH, ends the walk, whatever the data holds.
fn clip_cov_at_scale(idx: u32, p: vec2f, scale: f32) -> f32 {
	var cursor = idx;
	var coverage = 1.0;
	var depth = 0u;
	while (depth < MAX_CLIP_DEPTH) {
		let record = data[cursor + 3u];
		var current: f32;
		if RETAINED_PATHS && record.x > 1.5 {
			current = 0.0;
			if bitcast<u32>(record.z) != NONE {
				current = path_cov(bitcast<u32>(record.z), p, scale);
			}
		} else if SHAPE_CLIPS && record.x > 0.5 {
			current = edge_cov(shape_sample(bitcast<u32>(record.z), p).z * scale);
		} else {
			current = edge_cov(rrect_sd(p, data[cursor], data[cursor + 1u], data[cursor + 2u], record.w) * scale);
		}
		coverage = min(coverage, current);
		let parent = bitcast<u32>(record.y);
		if coverage <= 0.0 || parent >= cursor {
			break;
		}
		cursor = parent;
		depth += 1u;
	}
	return coverage;
}

fn clip_cov(idx: u32, p: vec2f) -> f32 {
	return clip_cov_at_scale(idx, p, g.scale);
}

// 4x4 ordered-dither offset in (-0.5, 0.5) for the device pixel `fp`.
fn bayer(fp: vec2f) -> f32 {
	let x = u32(fp.x) & 3u;
	let y = u32(fp.y) & 3u;
	let a = x ^ y;
	let v = ((a & 1u) << 3u) | ((y & 1u) << 2u) | (a & 2u) | ((y >> 1u) & 1u);
	return (f32(v) + 0.5) / 16.0 - 0.5;
}

// Quarter-ellipse arc length (Ramanujan), 0 when either radius is.
fn quarter_arc(r: vec2f) -> f32 {
	if r.x <= 0.0 || r.y <= 0.0 {
		return 0.0;
	}
	return 0.78539816 * (3.0 * (r.x + r.y) - sqrt((3.0 * r.x + r.y) * (r.x + 3.0 * r.y)));
}

// Clockwise side lengths, shared by dashed borders and registered perimeter
// paints.
fn perimeter_lengths(rect: vec4f, r0: vec4f, r1: vec4f, w: vec4f) -> vec4f {
	let extent = rect.zw - vec2f(w.w + w.y, w.x + w.z) * 0.5;
	var a = max(r0.xy - vec2f(w.w, w.x) * 0.5, vec2f(0.0));
	var b = max(r0.zw - vec2f(w.y, w.x) * 0.5, vec2f(0.0));
	var c = max(r1.xy - vec2f(w.y, w.z) * 0.5, vec2f(0.0));
	var d = max(r1.zw - vec2f(w.w, w.z) * 0.5, vec2f(0.0));
	if any(a <= vec2f(0.0)) { a = vec2f(0.0); }
	if any(b <= vec2f(0.0)) { b = vec2f(0.0); }
	if any(c <= vec2f(0.0)) { c = vec2f(0.0); }
	if any(d <= vec2f(0.0)) { d = vec2f(0.0); }
	let arcs = vec4f(quarter_arc(a), quarter_arc(b), quarter_arc(c), quarter_arc(d));
	return max(vec4f(
		extent.x - a.x - b.x,
		extent.y - b.y - c.y,
		extent.x - c.x - d.x,
		extent.y - d.y - a.y,
	) + (arcs + arcs.yzwx) * 0.5, vec4f(0.0));
}

// Position of p along the border's centerline: (side t r b l, arc length s
// from the side's start, side length). Each corner is a side boundary.
// Elliptical arc position uses normalized angle times Ramanujan arc length,
// matching the existing border pattern approximation, not exact elliptic
// arc-length integration.
fn border_perimeter(p: vec2f, rect: vec4f, r0: vec4f, r1: vec4f, w: vec4f) -> vec3f {
	let c0 = rect.xy + vec2f(w.w, w.x) * 0.5;
	let c1 = rect.xy + rect.zw - vec2f(w.y, w.z) * 0.5;
	let ra = perimeter_radius(r0.xy - vec2f(w.w, w.x) * 0.5);
	let rb = perimeter_radius(r0.zw - vec2f(w.y, w.x) * 0.5);
	let rc = perimeter_radius(r1.xy - vec2f(w.y, w.z) * 0.5);
	let rd = perimeter_radius(r1.zw - vec2f(w.w, w.z) * 0.5);
	let arcs = vec4f(quarter_arc(ra), quarter_arc(rb), quarter_arc(rc), quarter_arc(rd));
	let extent = c1 - c0;
	let lengths = max(vec4f(
		extent.x - ra.x - rb.x,
		extent.y - rb.y - rc.y,
		extent.x - rc.x - rd.x,
		extent.y - rd.y - ra.y,
	) + (arcs + arcs.yzwx) * 0.5, vec4f(0.0));
	// Corners clockwise from the top left. In corner k's quadrant, `a` is
	// the distance past its center along the previous side's outward
	// normal, `b` along side k's.
	let da = p - (c0 + ra);
	if !(-da.x <= 0.0 || -da.y <= 0.0) {
		let t = corner_turn(-da.y, -da.x, ra, w.w, w.x);
		return select(vec3f(0.0, arcs.x * (t - 0.5), lengths.x), vec3f(3.0, lengths.w - arcs.x * (0.5 - t), lengths.w), t < 0.5);
	}
	let db = p - vec2f(c1.x - rb.x, c0.y + rb.y);
	if !(-db.y <= 0.0 || db.x <= 0.0) {
		let t = corner_turn(db.x, -db.y, rb.yx, w.x, w.y);
		return select(vec3f(1.0, arcs.y * (t - 0.5), lengths.y), vec3f(0.0, lengths.x - arcs.y * (0.5 - t), lengths.x), t < 0.5);
	}
	let dc = p - (c1 - rc);
	if !(dc.x <= 0.0 || dc.y <= 0.0) {
		let t = corner_turn(dc.y, dc.x, rc, w.y, w.z);
		return select(vec3f(2.0, arcs.z * (t - 0.5), lengths.z), vec3f(1.0, lengths.y - arcs.z * (0.5 - t), lengths.y), t < 0.5);
	}
	let dd = p - vec2f(c0.x + rd.x, c1.y - rd.y);
	if !(dd.y <= 0.0 || -dd.x <= 0.0) {
		let t = corner_turn(-dd.x, dd.y, rd.yx, w.z, w.w);
		return select(vec3f(3.0, arcs.w * (t - 0.5), lengths.w), vec3f(2.0, lengths.z - arcs.w * (0.5 - t), lengths.z), t < 0.5);
	}
	let dist = vec4f(abs(p.y - c0.y), abs(p.x - c1.x), abs(p.y - c1.y), abs(p.x - c0.x));
	var side = 0u;
	var best = dist.x;
	if dist.y < best {
		best = dist.y;
		side = 1u;
	}
	if dist.z < best {
		best = dist.z;
		side = 2u;
	}
	if dist.w < best {
		side = 3u;
	}
	let s = vec4f(p.x - c0.x - ra.x, p.y - c0.y - rb.y, c1.x - rc.x - p.x, c1.y - rd.y - p.y);
	return vec3f(f32(side), arcs[side] * 0.5 + s[side], lengths[side]);
}

// A border corner's radius inset to the centerline: zero unless both axes
// stay positive.
fn perimeter_radius(r: vec2f) -> vec2f {
	let m = max(r, vec2f(0.0));
	return select(m, vec2f(0.0), m.x <= 0.0 || m.y <= 0.0);
}

// Normalized angle in [0, 1] around a corner from the previous side (0) to
// the next (1): `b` and `a` are the offsets along the next and previous
// sides' outward normals, `rk` the radii along them; the widths of the
// previous (`we`) and next (`wk`) sides stand in for a square corner.
fn corner_turn(b: f32, a: f32, rk: vec2f, we: f32, wk: f32) -> f32 {
	let div = select(vec2f(max(we, 1e-3), max(wk, 1e-3)), rk, rk.x > 0.0);
	return atan2(b / div.y, a / div.x) * 0.63661977;
}

fn paint_dither(c: vec4f, fp: vec2f) -> vec4f {
	let dither = bayer(fp) / 255.0;
	return vec4f(clamp(c.rgb + vec3f(dither), vec3f(0.0), vec3f(c.a)), c.a);
}

// Index in [1, count] of the first of the ordered stop offsets (rows `base`,
// `base + stride`, ...) after `t`, or at it unless `after`; `count` when there
// is none. Binary search: 32 halvings exhaust any u32 count.
fn stop_search(base: u32, stride: u32, count: u32, t: f32, after: bool) -> u32 {
	var lo = 1u;
	var hi = count;
	var step = 0u;
	while (step < 32u && lo < hi) {
		let mid = lo + (hi - lo) / 2u;
		let offset = data[base + stride * mid].x;
		if offset > t || (!after && offset == t) {
			hi = mid;
		} else {
			lo = mid + 1u;
		}
		step += 1u;
	}
	return lo;
}

// Ordered stops: offset row followed by the color in interpolation space.
fn gradient_stops(base: u32, count: u32, t: f32, later: bool) -> vec4f {
	let first = data[base].x;
	if t < first || (!later && t == first) {
		return data[base + 1u];
	}
	let i = stop_search(base, 2u, count, t, later);
	if i >= count {
		return data[base + 2u * (count - 1u) + 1u];
	}
	let at = base + 2u * i;
	let next = data[at].x;
	let previous = data[at - 2u].x;
	var f = 1.0;
	if next > previous {
		f = clamp((t - previous) / (next - previous), 0.0, 1.0);
	}
	return mix(data[at - 1u], data[at + 1u], f);
}

// One axis of a tile: (coordinate within the tile, 1), or zero when the point
// is outside the tile, in a `space` gap, or the repeat period is empty. Not a
// loop over the two axes: FXC rejects that one with X3511 (unable to unroll),
// which fails the whole pipeline.
fn tile_axis(local: f32, extent: f32, gap: f32, repeat: f32) -> vec2f {
	var at = local;
	if repeat > 0.5 {
		let period = extent + gap;
		if period <= 0.0 {
			return vec2f(0.0);
		}
		at -= floor(at / period) * period;
	}
	if at < 0.0 || at >= extent {
		return vec2f(0.0);
	}
	return vec2f(at, 1.0);
}

// Tile geometry is origin.xy/extent.zw, followed by metadata containing
// repeat.x/repeat.y/spacing.x/spacing.y. xy returns tile-local coordinates;
// z is zero for an invalid tile, no-repeat exterior, or a `space` gap.
// Untiled field/mesh coordinates still subtract their primitive origin.
fn paint_tile_local(p: vec2f, tile: vec4f, metadata: vec4f, tiled: bool) -> vec3f {
	let local = p - tile.xy;
	if !tiled {
		return vec3f(local, 1.0);
	}
	if any(tile.zw <= vec2f(0.0)) {
		return vec3f(0.0);
	}
	let x = tile_axis(local.x, tile.z, metadata.z, metadata.x);
	let y = tile_axis(local.y, tile.w, metadata.w, metadata.y);
	if x.y == 0.0 || y.y == 0.0 {
		return vec3f(0.0);
	}
	return vec3f(x.x, y.x, 1.0);
}

// Quadtree bins over a paint's local plane at `at` (`lib/gfx/src/bins.rs`):
// the data row and length of p's item list, the length at most `cap`. A
// point outside the grid, or still at a split after MAX_PAINT_BIN_DEPTH
// levels, has no items.
fn bin_list(at: u32, p: vec2f, cap: u32) -> vec2u {
	let grid = data[at];
	let cell = floor((p - grid.xy) / grid.z);
	if !all(cell >= vec2f(0.0)) || !(cell.x < grid.w) || !(cell.y < data[at + 1u].x) {
		return vec2u(0u);
	}
	var node = data[at + 2u + u32(cell.y) * u32(grid.w) + u32(cell.x)];
	var lo = grid.xy + cell * grid.z;
	var size = grid.z;
	var depth = 0u;
	while (depth < MAX_PAINT_BIN_DEPTH && node.y < 0.0) {
		size *= 0.5;
		let right = p.x >= lo.x + size;
		let below = p.y >= lo.y + size;
		lo += vec2f(select(0.0, size, right), select(0.0, size, below));
		node = data[u32(node.x) + select(0u, 1u, right) + select(0u, 2u, below)];
		depth += 1u;
	}
	if !(node.y >= 0.0) {
		return vec2u(0u);
	}
	return vec2u(u32(node.x), min(u32(node.y), cap));
}

fn cross_2d(a: vec2f, b: vec2f) -> f32 {
	return a.x * b.y - a.y * b.x;
}

// Header: kind, triangle count, bins row, tiled. Triangles are position and
// premultiplied color rows for a, b and c; a fragment tests only those its
// bin lists, in draw order.
fn mesh_paint(base: u32, p: vec2f) -> vec4f {
	let header = data[base];
	let tile = paint_tile_local(p, data[base + 1u], data[base + 2u], header.w > 0.5);
	if tile.z <= 0.0 {
		return vec4f(0.0);
	}
	let local = tile.xy;
	let list = bin_list(u32(header.z), local, MAX_MESH_TRIANGLES);
	var color = vec4f(0.0);
	var coverage_sum = 0.0;
	var i = 0u;
	while (i < list.y) {
		let at = u32(data[list.x + i / 4u][i % 4u]);
		i += 1u;
		let a = data[at].xy;
		let ab = data[at + 2u].xy - a;
		let ac = data[at + 4u].xy - a;
		let determinant = cross_2d(ab, ac);
		if abs(determinant) <= 1e-8 {
			continue;
		}
		let rel = local - a;
		let v = cross_2d(rel, ac) / determinant;
		let w = cross_2d(ab, rel) / determinant;
		let u = 1.0 - v - w;
		let altitude = vec3f(abs(determinant)) / max(vec3f(length(ac - ab), length(ac), length(ab)), vec3f(1e-6));
		let distances = vec3f(u, v, w) * altitude;
		let coverage = edge_cov(-min(distances.x, min(distances.y, distances.z)) * g.scale);
		if coverage <= 0.0 {
			continue;
		}
		let barycentric = max(vec3f(u, v, w), vec3f(0.0));
		let sum = dot(barycentric, vec3f(1.0));
		let sample = (data[at + 1u] * barycentric.x + data[at + 3u] * barycentric.y + data[at + 5u] * barycentric.z) / sum;
		if coverage >= 1.0 {
			return sample;
		}
		// Adjacent triangles add their complementary shared-edge coverage
		// instead of producing a dark seam. Exterior edges remain analytic
		// AA even for single-sample targets.
		color += sample * coverage;
		coverage_sum += coverage;
	}
	return color / max(coverage_sum, 1.0);
}

// The offset and state of a two-circle radial gradient: invalid (0), an
// ordinary offset (1), or the first/last stop of a collapsed ring (2/3).
fn focal_offset(p: vec2f, geo: vec4f, focus: vec4f, pad: bool) -> vec2f {
	// Normalize lengths before forming squared coefficients, so a change of
	// gradient units compensated by its transform doesn't alter the result.
	let delta = geo.xy - focus.xy;
	let unit = max(max(abs(delta.x), abs(delta.y)), max(geo.z, focus.z));
	if unit == 0.0 {
		return vec2f(0.0);
	}
	let q = (p - focus.xy) / unit;
	let d = delta / unit;
	let r0 = focus.z / unit;
	let dr = (geo.z - focus.z) / unit;
	if all(d == vec2f(0.0)) {
		if dr == 0.0 {
			if !pad || r0 == 0.0 {
				return vec2f(0.0);
			}
			return vec2f(0.0, select(2.0, 3.0, length(q) >= r0));
		}
		return vec2f((length(q) - r0) / dr, 1.0);
	}
	let dd = dot(d, d);
	let a = dd - dr * dr;
	let b = -(dot(q, d) + r0 * dr);
	let c = dot(q, q) - r0 * r0;
	var t: f32;
	if abs(a) <= 1e-7 * (dd + dr * dr) {
		if b == 0.0 {
			return vec2f(0.0);
		}
		t = -c / (2.0 * b);
	} else {
		let disc = b * b - a * c;
		if disc < 0.0 {
			return vec2f(0.0);
		}
		// Avoid subtracting almost equal values for the smaller root.
		let root = sqrt(disc);
		let numerator = -b - select(-root, root, b >= 0.0);
		var t0 = -b / a;
		var t1 = t0;
		if numerator != 0.0 {
			t0 = numerator / a;
			t1 = c / numerator;
		}
		t = max(t0, t1);
		if r0 + t * dr < 0.0 {
			t = min(t0, t1);
		}
	}
	return vec2f(t, select(1.0, 0.0, r0 + t * dr < 0.0));
}

// Offset of `p` around a conic gradient: the turns swept clockwise (y down)
// from `angle` radians off up, about `center`, in [0, 1).
fn conic_offset(p: vec2f, center: vec2f, angle: f32) -> f32 {
	let d = p - center;
	return fract((atan2(d.x, -d.y) - angle) / 6.283185307179586);
}

fn gradient_color(color: vec4f, flags: u32) -> vec4f {
	let straight = (flags & 4u) != 0u;
	if (flags & 8u) != 0u {
		if color.a <= 0.0 {
			return vec4f(0.0);
		}
		let linear = select(color.rgb / color.a, color.rgb, straight);
		let rgb = select(
			1.055 * pow(linear, vec3f(1.0 / 2.4)) - 0.055,
			12.92 * linear, linear <= vec3f(0.0031308)
		);
		return vec4f(rgb * color.a, color.a);
	}
	if straight {
		return vec4f(color.rgb * color.a, color.a);
	}
	return color;
}

const GRADIENT_PREMULTIPLIED_SRGB: u32 = 0u;

fn sample_gradient_stops(base: u32, count: u32, t: f32, flags: u32) -> vec4f {
	if count == 0u {
		return vec4f(0.0);
	}
	return gradient_color(gradient_stops(base, count, t, (flags & 16u) != 0u), flags);
}

// Registered paint shader helper. The rows already contain premultiplied
// sRGB colors and a hard stop uses the earlier color at its exact offset.
fn paint_stops(base: u32, count: u32, t: f32) -> vec4f {
	return sample_gradient_stops(base, count, t, GRADIENT_PREMULTIPLIED_SRGB);
}

// Gradient: kind (0 linear, 1 ellipse, 2 conic, 4 focal), stop count,
// spread (0 pad, 1 unit repeat, 2 unit reflect, 3 stop repeat), flags.
// Geometry follows, then optional tile rows (bit 0), inverse transform
// rows (bit 1) and the focal circle (kind 4). Each stop is two rows.
fn gradient(base: u32, h: vec4f, p_in: vec2f, fp: vec2f) -> vec4f {
	let n = u32(h.y);
	let geo = data[base + 1u];
	let flags = u32(h.w);
	var stop_base = base + 2u;
	var p = p_in;
	if (flags & 1u) != 0u {
		let tile = paint_tile_local(p, data[stop_base], data[stop_base + 1u], true);
		if tile.z <= 0.0 {
			return vec4f(0.0);
		}
		p = tile.xy;
		stop_base += 2u;
	}
	if (flags & 2u) != 0u {
		let px = data[stop_base];
		let py = data[stop_base + 1u];
		p = vec2f(dot(px.xy, p) + px.z, dot(py.xy, p) + py.z);
		stop_base += 2u;
	}
	var t: f32;
	if h.x == 0.0 {
		let d = geo.zw - geo.xy;
		let l2 = dot(d, d);
		t = select(0.0, dot(p - geo.xy, d) / l2, l2 > 0.0);
	} else if h.x == 1.0 {
		t = length((p - geo.xy) / max(geo.zw, vec2f(1e-6)));
	} else if h.x == 2.0 {
		t = conic_offset(p, geo.xy, geo.z);
	} else {
		let radial = focal_offset(p, geo, data[stop_base], h.z == 0.0);
		stop_base += 1u;
		if radial.y == 0.0 {
			return vec4f(0.0);
		}
		if radial.y > 1.0 {
			let i = select(0u, n - 1u, radial.y == 3.0);
			return paint_dither(gradient_color(data[stop_base + 2u * i + 1u], flags), fp);
		}
		t = radial.x;
	}
	if h.z == 1.0 {
		t = fract(t);
	} else if h.z == 2.0 {
		t = 1.0 - abs(2.0 * fract(t * 0.5) - 1.0);
	} else if h.z == 3.0 {
		let first = data[stop_base].x;
		let span = data[stop_base + 2u * (n - 1u)].x - first;
		if span > 0.0 {
			t = first + fract((t - first) / span) * span;
		}
	}
	return paint_dither(sample_gradient_stops(stop_base, n, t, flags), fp);
}
