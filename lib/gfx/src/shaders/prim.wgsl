// Instanced uber-shader for every 2D primitive. Appended to common.wgsl.

struct VOut {
	@builtin(position) pos: vec4f,
	@location(0) @interpolate(perspective, SAMPLING) p: vec2f,
	@location(1) @interpolate(flat) idx: u32,
};

// `Prim::kind`'s low bits name the kind; for the kinds drawing a rounded
// rect (0, 1, 4) the high bits hold its corner exponent above 2 in 1/8192
// steps (`gpu_types::kind::corners`).
fn prim_kind(pr: Prim) -> u32 {
	return pr.kind & 0xffffu;
}

fn prim_exponent(pr: Prim) -> f32 {
	return 2.0 + f32(pr.kind >> 16u) / 8192.0;
}

fn quad_corner(v: u32) -> vec2f {
	return vec2f(f32(v & 1u), f32(v >> 1u));
}

@vertex
fn vs_prim(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> VOut {
	let pr = prims[i];
	let corner = quad_corner(v);
	let p = pr.quad.xy + corner * pr.quad.zw;
	var o: VOut;
	o.pos = vec4f(to_ndc(p), 0.0, 1.0);
	o.p = p;
	o.idx = i;
	return o;
}

// Solid fills cover large surfaces. Fetch their instance data per vertex,
// not once for every covered pixel.
struct FillOut {
	@builtin(position) pos: vec4f,
	@location(0) @interpolate(perspective, SAMPLING) p: vec2f,
	@location(1) @interpolate(flat) rect: vec4f,
	@location(2) @interpolate(flat) r0: vec4f,
	@location(3) @interpolate(flat) r1: vec4f,
	@location(4) @interpolate(flat) color: vec4f,
	@location(5) @interpolate(flat) clip: u32,
	@location(6) @interpolate(flat) e: f32,
};

@vertex
fn vs_fill(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> FillOut {
	let pr = prims[i];
	let corner = quad_corner(v);
	let p = pr.quad.xy + corner * pr.quad.zw;
	var o: FillOut;
	o.pos = vec4f(to_ndc(p), 0.0, 1.0);
	o.p = p;
	o.rect = pr.rect;
	o.r0 = pr.r0;
	o.r1 = pr.r1;
	o.color = pr.color;
	o.clip = pr.clip;
	o.e = prim_exponent(pr);
	return o;
}

// The planner has removed the AA fringe and proved the clip covers the rect.
struct SolidOut {
	@builtin(position) pos: vec4f,
	@location(0) @interpolate(flat) color: vec4f,
};

@vertex
fn vs_solid(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> SolidOut {
	let pr = prims[i];
	let p = pr.quad.xy + quad_corner(v) * pr.quad.zw;
	return SolidOut(vec4f(to_ndc(p), 0.0, 1.0), pr.color);
}

@fragment
fn fs_solid(in: SolidOut) -> @location(0) vec4f {
	return in.color;
}

struct ImageOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(flat) opacity_sampling: vec2f,
};

@vertex
fn vs_image(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> ImageOut {
	let pr = prims[i];
	let corner = quad_corner(v);
	let p = pr.quad.xy + corner * pr.quad.zw;
	return ImageOut(vec4f(to_ndc(p), 0.0, 1.0), corner, pr.p0.xz);
}

@fragment
fn fs_image(in: ImageOut) -> @location(0) vec4f {
	return sample_image(in.uv, in.opacity_sampling.y, dpdx(in.uv), dpdy(in.uv))
		* in.opacity_sampling.x;
}

// `paint_main` follows this file: the built-in paints (prim_paint.wgsl), or
// a registered paint kind's own for its pipeline.
fn paint(pr: Prim, p: vec2f, fp: vec2f) -> vec4f {
	if pr.paint == NONE {
		return pr.color;
	}
	return paint_main(pr, p, fp);
}

// A primitive's shading before its paint. FXC (Direct3D's compiler)
// inlines every call, and a `paint` call site brings the whole gradient
// and mesh machinery with it; a call per primitive kind
// took it about twelve seconds per pipeline, against one with a single call.
// Kinds report what the paint is applied to instead, and `fs_prim` evaluates
// the paint once.
struct Shaded {
	color: vec4f,
	scale: f32,
	ink:   u32,
};

// `color` is final: no paint.
const INK_NONE: u32 = 0u;
// The final color is the paint times `scale`.
const INK_FILL: u32 = 1u;
// The final color is `color` times the paint's alpha times `scale`.
const INK_ALPHA: u32 = 2u;

fn shaded_color(color: vec4f) -> Shaded {
	return Shaded(color, 1.0, INK_NONE);
}

fn shaded_fill(scale: f32) -> Shaded {
	return Shaded(vec4f(0.0), scale, INK_FILL);
}

// Coverage of the dashed (style 1) or dotted (style 2) pattern at p on a
// border side of width `w`, `ring` being the plain ring coverage: a whole
// number of periods per side, a dash or dot centered on each corner.
fn border_pattern(p: vec2f, pr: Prim, ring: f32) -> f32 {
	let at = border_perimeter(p, pr.rect, pr.r0, pr.r1, pr.p0);
	let side = u32(at.x);
	let style = pr.p1[side];
	if style < 0.5 {
		return ring;
	}
	let w = pr.p0[side];
	let unit = select(max(3.0 * w, 2.0), w, style > 1.5);
	let per = at.z / max(1.0, round(at.z / (2.0 * unit)));
	if per <= 0.0 {
		return ring;
	}
	let along = at.y - round(at.y / per) * per;
	if style > 1.5 {
		let across = rrect_sd(p, pr.rect, pr.r0, pr.r1, prim_exponent(pr)) + w * 0.5;
		return edge_cov((length(vec2f(along, across)) - w * 0.5) * g.scale);
	}
	return ring * edge_cov((abs(along) - per * 0.25) * g.scale);
}

// Fill (p0 == 0), uniform ring or per-side border (p0 = widths t r b l,
// p1 = styles t r b l: 0 solid, 1 dashed, 2 dotted).
fn shade_rrect(pr: Prim, p: vec2f) -> Shaded {
	let e = prim_exponent(pr);
	let outer = rrect_cov(p, pr.rect, pr.r0, pr.r1, e);
	if outer <= 0.0 {
		// The ink of a covered pixel, not INK_NONE (see `fs_prim`).
		return shaded_fill(0.0);
	}
	let w = pr.p0;
	if all(w == vec4f(0.0)) {
		return shaded_fill(outer);
	}
	let ir = vec4f(pr.rect.x + w.w, pr.rect.y + w.x, pr.rect.z - w.y - w.w, pr.rect.w - w.x - w.z);
	var inner = 0.0;
	if ir.z > 0.0 && ir.w > 0.0 {
		// Superellipse corners shrink by the widths times `apex_scale`, as
		// `Radii::inset` does, keeping the border's width around the curve.
		let k = apex_scale(e);
		let i0 = max(pr.r0 - vec4f(w.w, w.x, w.y, w.x) * k, vec4f(0.0));
		let i1 = max(pr.r1 - vec4f(w.y, w.z, w.w, w.z) * k, vec4f(0.0));
		inner = rrect_cov(p, ir, i0, i1, e);
	}
	var cov = outer * (1.0 - inner);
	if cov <= 0.0 {
		return shaded_color(vec4f(0.0));
	}
	if any(pr.p1 != vec4f(0.0)) {
		cov = border_pattern(p, pr, cov);
		if cov <= 0.0 {
			return shaded_color(vec4f(0.0));
		}
	}
	if pr.extra == NONE {
		return shaded_fill(cov);
	}
	// Side ownership: the side whose width-normalized distance is smallest;
	// equal normalized distances trace the outer->inner corner diagonal.
	let big = 1e9;
	let d = vec4f(
		select(big, (p.y - pr.rect.y) / w.x, w.x > 0.0),
		select(big, (pr.rect.x + pr.rect.z - p.x) / w.y, w.y > 0.0),
		select(big, (pr.rect.y + pr.rect.w - p.y) / w.z, w.z > 0.0),
		select(big, (p.x - pr.rect.x) / w.w, w.w > 0.0),
	);
	var m1 = select(0u, 1u, d.y < d.x);
	m1 = select(m1, 2u, d.z < d[m1]);
	m1 = select(m1, 3u, d.w < d[m1]);
	var m2 = select(0u, 1u, m1 == 0u);
	m2 = select(m2, 1u, m1 != 1u && d.y < d[m2]);
	m2 = select(m2, 2u, m1 != 2u && d.z < d[m2]);
	m2 = select(m2, 3u, m1 != 3u && d.w < d[m2]);
	let c1 = data[pr.extra + m1];
	let c2 = data[pr.extra + m2];
	var color = c1;
	if d[m2] < big {
		let s = (d[m2] - d[m1]) * min(w[m1], w[m2]) * g.scale * 0.70710678;
		color = mix(c2, c1, edge_cov(-s));
	}
	return shaded_color(color * cov);
}

// The horizontal term of a quadrature step centered at height `ym`: the
// blurred extent between the corner-adjusted sides, `phi_left`/`phi_right`
// being the straight sides' terms.
fn blur_row(px: f32, ym: f32, rect: vec4f, r0: vec4f, r1: vec4f, e: f32, inv_e: f32, inv_s: f32, phi_left: f32, phi_right: f32) -> f32 {
	let top = rect.y;
	let bottom = rect.y + rect.w;
	let left = rect.x;
	let right = rect.x + rect.z;
	let tl = r0.xy;
	let tr = r0.zw;
	let br = r1.xy;
	let bl = r1.zw;
	var xl = left;
	var hl = phi_left;
	if tl.y > 0.0 && ym < top + tl.y {
		let k = (top + tl.y - ym) / tl.y;
		xl = left + tl.x * (1.0 - superellipse_arc_f32(k, e, inv_e));
		hl = phi(px - xl, inv_s);
	} else if bl.y > 0.0 && ym > bottom - bl.y {
		let k = (ym - bottom + bl.y) / bl.y;
		xl = left + bl.x * (1.0 - superellipse_arc_f32(k, e, inv_e));
		hl = phi(px - xl, inv_s);
	}
	var xr = right;
	var hr = phi_right;
	if tr.y > 0.0 && ym < top + tr.y {
		let k = (top + tr.y - ym) / tr.y;
		xr = right - tr.x * (1.0 - superellipse_arc_f32(k, e, inv_e));
		hr = phi(px - xr, inv_s);
	} else if br.y > 0.0 && ym > bottom - br.y {
		let k = (ym - bottom + br.y) / br.y;
		xr = right - br.x * (1.0 - superellipse_arc_f32(k, e, inv_e));
		hr = phi(px - xr, inv_s);
	}
	return select(0.0, hl - hr, xr > xl);
}

// Gaussian-blurred rounded rect: exact erf across x, 16-step erf-weighted
// quadrature down y with the corner-adjusted horizontal extent per step.
fn blurred_rrect(p: vec2f, rect: vec4f, r0: vec4f, r1: vec4f, e: f32, sigma: f32) -> f32 {
	if rect.z <= 0.0 || rect.w <= 0.0 {
		return 0.0;
	}
	let top = rect.y;
	let bottom = rect.y + rect.w;
	let lo = max(top, p.y - 3.0 * sigma);
	let hi = min(bottom, p.y + 3.0 * sigma);
	if hi <= lo {
		return 0.0;
	}
	let inv_s = 1.0 / (1.41421356 * sigma);
	let inv_e = 1.0 / e;
	// Where a corner's curved side lies at least four sigma away across x it
	// changes nothing; each corner's band (tl, tr, br, bl) shrinks to the rows
	// whose curve comes nearer, and a side whose corners both drop out loses
	// its radii.
	let reach = 4.0 * sigma;
	let rx = vec4f(r0.x, r0.z, r1.x, r1.z);
	let ry = vec4f(r0.y, r0.w, r1.y, r1.w);
	let left_gap = p.x - rect.x - reach;
	let right_gap = (rect.x + rect.z) - reach - p.x;
	let q = clamp(vec4f(left_gap, right_gap, right_gap, left_gap) / max(rx, vec4f(1e-6)), vec4f(0.0), vec4f(1.0));
	// The rows where the curve lies more than `gap` in from the side: a
	// corner of exponent e lies 1 - (1 - k^e)^(1/e) radii in at row k (0 at
	// its straight end, 1 at its corner), past q from k = (1 - (1-q)^e)^(1/e).
	let band = ry * (vec4f(1.0) - superellipse_arc(vec4f(1.0) - q, e));
	let left_on = band.x > 0.0 || band.w > 0.0;
	let right_on = band.y > 0.0 || band.z > 0.0;
	let c0 = vec4f(select(vec2f(0.0), r0.xy, left_on), select(vec2f(0.0), r0.zw, right_on));
	let c1 = vec4f(select(vec2f(0.0), r1.xy, right_on), select(vec2f(0.0), r1.zw, left_on));
	let band_top = max(band.x, band.y);
	let band_bottom = max(band.z, band.w);
	let phi_left = phi(p.x - rect.x, inv_s);
	let phi_right = phi(p.x - (rect.x + rect.z), inv_s);
	// Between the corner bands the horizontal extent is constant.
	if lo >= top + band_top && hi <= bottom - band_bottom {
		return clamp((phi(hi - p.y, inv_s) - phi(lo - p.y, inv_s)) * (phi_left - phi_right), 0.0, 1.0);
	}
	// Only steps [0, n_top) and [n_bot, steps) center in a corner band (a
	// step misplaced by rounding sits at the band's edge, where the corner
	// adds nothing). The steps between share the straight sides'
	// horizontal term: one combined step from row n_top to n_bot, whose
	// weight is the CDF difference over their span, replaces them.
	let steps = 16u;
	let dy = (hi - lo) / f32(steps);
	let n_top = u32(clamp(ceil((top + band_top - lo) / dy - 0.5), 0.0, f32(steps)));
	let n_bot = u32(clamp(floor((bottom - band_bottom - lo) / dy - 0.5) + 1.0, 0.0, f32(steps)));
	var prev = phi(lo - p.y, inv_s);
	var sum = 0.0;
	var end = 0u;
	while end < steps {
		end = max(end + 1u, select(0u, n_bot, end == n_top));
		let y1 = lo + dy * f32(end);
		let next = phi(y1 - p.y, inv_s);
		sum += (next - prev) * blur_row(p.x, y1 - 0.5 * dy, rect, c0, c1, e, inv_e, inv_s, phi_left, phi_right);
		prev = next;
	}
	return clamp(sum, 0.0, 1.0);
}

// Outer shadows are clipped to outside the box, inset shadows to inside.
// rect/r0/r1 = shadow shape (its corner exponent in `kind`), p1 = box rect,
// data[extra..extra+2] = box radii, p0 = (sigma, inset, box corner exponent).
fn shade_shadow(pr: Prim, p: vec2f) -> vec4f {
	let sigma = pr.p0.x;
	let inset = pr.p0.y > 0.5;
	let e = prim_exponent(pr);
	let box_cov = rrect_cov(p, pr.p1, data[pr.extra], data[pr.extra + 1u], pr.p0.z);
	if (inset && box_cov <= 0.0) || (!inset && box_cov >= 1.0) {
		return vec4f(0.0);
	}
	var shape: f32;
	if sigma * g.scale < 0.1 {
		if pr.rect.z <= 0.0 || pr.rect.w <= 0.0 {
			shape = 0.0;
		} else {
			shape = rrect_cov(p, pr.rect, pr.r0, pr.r1, e);
		}
	} else {
		shape = blurred_rrect(p, pr.rect, pr.r0, pr.r1, e, sigma);
	}
	if inset {
		return pr.color * (box_cov * (1.0 - shape));
	}
	return pr.color * (shape * (1.0 - box_cov));
}

// Signed distance to the part [u0, u1] (arc length from `a`) of a line with
// unit direction `dir`; each end is round (capsule) or butt (box).
fn interval_sd(p: vec2f, a: vec2f, dir: vec2f, u0: f32, u1: f32, c0: bool, c1: bool, hw: f32) -> f32 {
	let rel = p - a;
	let u = dot(rel, dir);
	let v = abs(dot(rel, vec2f(-dir.y, dir.x)));
	let c = 0.5 * (u0 + u1);
	let hl = 0.5 * (u1 - u0);
	let qx = abs(u - c) - hl;
	let rnd = select(c1, c0, u < c);
	if rnd {
		return length(vec2f(max(qx, 0.0), v)) - hw;
	}
	let e = vec2f(qx, v - hw);
	return length(max(e, vec2f(0.0))) + min(max(e.x, e.y), 0.0);
}

// Clips a dash interval (arc length) to a segment and measures it.
fn dash_sd(
	p: vec2f,
	a: vec4f,
	dir: vec2f,
	len: f32,
	s_lo: f32,
	s_hi: f32,
	first: bool,
	last: bool,
	round_caps: bool,
	hw: f32,
) -> f32 {
	var u0 = s_lo - a.z;
	var u1 = s_hi - a.z;
	if u1 < 0.0 || u0 > len {
		return 1e9;
	}
	var c0 = round_caps;
	var c1 = round_caps;
	if u0 <= 0.0 {
		u0 = 0.0;
		c0 = !first || round_caps;
	}
	if u1 >= len {
		u1 = len;
		c1 = !last || round_caps;
	}
	return interval_sd(p, a.xy, dir, u0, u1, c0, c1, hw);
}

// One stroke tile: p0 = (half width, header index, segment list index, count),
// at most MAX_TILE_SEGMENTS segments.
// Header: [pts, npts, dash, ndash], [dash total, dash offset, round caps, 0].
// Points: (x, y, cumulative length, 0). Segment list: 4 indices per vec4.
// Dash rows: (length, running sum before, running sum after, 0).
fn shade_stroke(pr: Prim, p: vec2f) -> f32 {
	let hw = pr.p0.x;
	let hdr = u32(pr.p0.y);
	let list = u32(pr.p0.z);
	let count = min(u32(pr.p0.w), MAX_TILE_SEGMENTS);
	let h0 = data[hdr];
	let h1 = data[hdr + 1u];
	let pts = u32(h0.x);
	let npts = u32(h0.y);
	let dash = u32(h0.z);
	let ndash = u32(h0.w);
	let total = h1.x;
	let offset = h1.y;
	let round_caps = h1.z > 0.5;
	var best = 1e9;
	var k = 0u;
	while (k < count) {
		var word = data[list + k / 4u];
		let seg = u32(word[k % 4u]);
		k += 1u;
		let a = data[pts + seg];
		let b = data[pts + seg + 1u];
		let first = seg == 0u;
		let last = seg + 2u >= npts;
		let ab = b.xy - a.xy;
		let len = length(ab);
		var dir = vec2f(1.0, 0.0);
		if len > 1e-6 {
			dir = ab / len;
		}
		if ndash == 0u {
			let c0 = !first || round_caps;
			let c1 = !last || round_caps;
			best = min(best, interval_sd(p, a.xy, dir, 0.0, len, c0, c1, hw));
			continue;
		}
		// Every dash of this segment lies in its round-capped capsule: past
		// the best distance so far or the coverage ramp, none can count.
		let along = dot(p - a.xy, dir);
		let across = dot(p - a.xy, vec2f(-dir.y, dir.x));
		let reach = length(vec2f(max(abs(along - 0.5 * len) - 0.5 * len, 0.0), across)) - hw;
		if reach >= best || edge_cov(reach * g.scale) <= 0.0 {
			continue;
		}
		let u = clamp(along, 0.0, len);
		let s = a.z + u;
		let x = s + offset;
		let local = x - floor(x / total) * total;
		// The first interval ending past `local`: a binary search over the
		// running sums, at most 32 halvings of a u32 range. Past the last
		// interval (rounding), the last one, measured from the pattern's end.
		var lo = 0u;
		var hi = ndash;
		var step = 0u;
		while (step < 32u && lo < hi) {
			let mid = (lo + hi) / 2u;
			if local < data[dash + mid].z {
				hi = mid;
			} else {
				lo = mid + 1u;
			}
			step += 1u;
		}
		var j = lo;
		var acc: f32;
		if j < ndash {
			acc = data[dash + j].y;
		} else {
			j = ndash - 1u;
			acc = data[dash + j].z;
		}
		let start = s - (local - acc);
		let lj = data[dash + j].x;
		if (j & 1u) == 0u {
			best = min(best, dash_sd(p, a, dir, len, start, start + lj, first, last, round_caps, hw));
		} else {
			let lp = data[dash + j - 1u].x;
			let ln = data[dash + (j + 1u) % ndash].x;
			best = min(best, dash_sd(p, a, dir, len, start - lp, start, first, last, round_caps, hw));
			best = min(best, dash_sd(p, a, dir, len, start + lj, start + lj + ln, first, last, round_caps, hw));
		}
	}
	return edge_cov(best * g.scale);
}

// The center of the pixel holding the surface point `p` (logical px): where
// textures are read, so MSAA's per-sample shading keeps glyphs and images
// as sharp as a pixel-rate pass draws them.
fn pixel_center(p: vec2f) -> vec2f {
	return g.origin + (floor((p - g.origin) * g.scale) + 0.5) / g.scale;
}

// Signed length of the tile material between a repeat's origin and `p`.
fn image_tile_length(p: f32, size: f32, period: f32) -> f32 {
	let n = floor(p / period);
	return n * size + clamp(p - n * period, 0.0, size);
}

// (UV, pixel coverage), including `space` gaps smaller than a device pixel.
fn image_tile_axis(p: f32, size: f32, gap: f32, repeat: f32) -> vec2f {
	let half_pixel = 0.5 / g.scale;
	if repeat > 0.5 {
		let period = size + gap;
		let local = p - floor(p / period) * period;
		if gap <= 0.0 {
			return vec2f(local / size, 1.0);
		}
		let coverage = image_tile_length(local + half_pixel, size, period)
			- image_tile_length(local - half_pixel, size, period);
		let nearest = select(local, local - period, local - size > period - local);
		return vec2f(clamp(nearest / size, 0.0, 1.0), clamp(coverage * g.scale, 0.0, 1.0));
	}
	let coverage = min(p + half_pixel, size) - max(p - half_pixel, 0.0);
	return vec2f(clamp(p / size, 0.0, 1.0), clamp(coverage * g.scale, 0.0, 1.0));
}

// Exact texel sampling shared by ordinary text and the general pipeline.
fn glyph_texel(pr: Prim, pc: vec2f) -> vec4f {
	return atlas_texel(pr, pc, pr.kind == 3u);
}

// The exact texel of `pr`'s glyph at `pc`: from the RGBA atlas when `rgba`,
// else A8 splatted.
fn atlas_texel(pr: Prim, pc: vec2f, rgba: bool) -> vec4f {
	let uv = pr.p1;
	let local = clamp(floor((pc - pr.quad.xy) * g.scale), vec2f(0.0), uv.zw - vec2f(1.0));
	if rgba {
		return textureLoad(color_atlas, vec2i(uv.xy + local), i32(pr.p0.x), 0);
	}
	return vec4f(textureLoad(mono_atlas, vec2i(uv.xy + local), i32(pr.p0.x), 0).r);
}

// Bilinear filtering of one atlas slot with transparent extension. Clamp
// the sampler to this glyph's texel centers, then restore the fractional
// edge coverage that zero texels outside the slot would contribute.
fn glyph_sample(uv: vec4f, local: vec2f, layer: i32, colored: bool) -> vec4f {
	let edge = clamp(min(local + vec2f(0.5), uv.zw + vec2f(0.5) - local), vec2f(0.0), vec2f(1.0));
	let coverage = edge.x * edge.y;
	if coverage <= 0.0 {
		return vec4f(0.0);
	}
	let at = uv.xy + clamp(local, vec2f(0.5), max(uv.zw - vec2f(0.5), vec2f(0.5)));
	if colored {
		let size = vec2f(textureDimensions(color_atlas));
		return textureSampleLevel(color_atlas, lin, at / size, layer, 0.0) * coverage;
	}
	let size = vec2f(textureDimensions(mono_atlas));
	return vec4f(textureSampleLevel(mono_atlas, lin, at / size, layer, 0.0).r * coverage);
}

// With one texel between taps, a fractional glyph origin splits each tap
// over the same two neighbors. Fold that split into the texel weights
// before pairing: directly merging the fractional taps would lose a texel.
fn glyph_pair(i: i32, phase: f32, radius: i32, stride: f32) -> vec2f {
	let at = vec3f(f32(i)) + vec3f(-1.0, 0.0, 1.0);
	let d = at * stride;
	let w = select(vec3f(0.0), exp(-0.5 * d * d), abs(at) <= vec3f(f32(radius)));
	let pair = mix(w.yz, w.xy, vec2f(phase));
	let total = pair.x + pair.y;
	return vec2f(f32(i) + pair.y / max(total, 1e-20), total);
}

fn glyph_blur(pr: Prim, local: vec2f, colored: bool) -> vec4f {
	let uv = pr.p1;
	let layer = i32(pr.p0.x);
	let sigma = pr.p0.z;
	if sigma <= 1e-4 {
		return glyph_sample(uv, local, layer, colored);
	}
	// Half-sigma spacing (at least one device pixel) covers three sigma
	// with at most 13x13 taps.
	let spacing = max(1.0 / g.scale, sigma * 0.5);
	let ratio = uv.zw / pr.rect.zw;
	let radius = min(i32(ceil(3.0 * sigma / spacing)), 6);
	let inv_sigma = 1.0 / sigma;
	let step = spacing * ratio;
	var sum = vec4f(0.0);
	if all(step == vec2f(1.0)) {
		let base = floor(local - 0.5);
		let center = base + 0.5;
		let phase = local - center;
		let lo = max(vec2i(-radius), -vec2i(base));
		let hi = min(vec2i(radius + 1), vec2i(uv.zw - base) - 1);
		// glyph_sample supplies transparent extension if the last pair
		// straddles the slot edge.
		var y = lo.y;
		while (y <= hi.y) {
			let py = glyph_pair(y, phase.y, radius, spacing * inv_sigma);
			var x = lo.x;
			while (x <= hi.x) {
				let px = glyph_pair(x, phase.x, radius, spacing * inv_sigma);
				sum += glyph_sample(uv, center + vec2f(px.x, py.x), layer, colored) * (px.y * py.y);
				x += 2;
			}
			y += 2;
		}
	} else {
		// Scaled or sparse taps need their original bilinear footprints.
		let first = clamp(floor((vec2f(-0.5) - local) / step), vec2f(-f32(radius)), vec2f(f32(radius + 1)));
		let last = clamp(ceil((uv.zw + vec2f(0.5) - local) / step), vec2f(-f32(radius + 1)), vec2f(f32(radius)));
		let lo = vec2i(first);
		let hi = vec2i(last);
		var y = lo.y;
		while (y <= hi.y) {
			let dy = f32(y) * spacing * inv_sigma;
			let wy = exp(-0.5 * dy * dy);
			var x = lo.x;
			while (x <= hi.x) {
				let delta = vec2f(f32(x), f32(y)) * spacing;
				let dx = f32(x) * spacing * inv_sigma;
				let weight = wy * exp(-0.5 * dx * dx);
				sum += glyph_sample(uv, local + delta * ratio, layer, colored) * weight;
				x += 1;
			}
			y += 1;
		}
	}
	// The weights are separable, so their sum is one axis's sum squared.
	var axis = 0.0;
	var x = -radius;
	while (x <= radius) {
		let dx = f32(x) * spacing * inv_sigma;
		axis += exp(-0.5 * dx * dx);
		x += 1;
	}
	return sum / max(axis * axis, 1e-6);
}

fn shade_glyph_effect(pr: Prim, pc: vec2f) -> Shaded {
	let uv = pr.p1;
	if any(pr.rect.zw <= vec2f(0.0)) || any(uv.zw <= vec2f(0.0)) || pr.p0.y <= 0.0 {
		return shaded_color(vec4f(0.0));
	}
	let colored = pr.kind == 9u;
	var local = (pc - pr.rect.xy) / pr.rect.zw * uv.zw;
	local = select(local, uv.zw - local, pr.r0.xy < vec2f(0.0));
	let sample = glyph_blur(pr, local, colored);
	let opacity = clamp(pr.p0.y, 0.0, 1.0);
	if colored {
		return Shaded(sample, opacity, INK_ALPHA);
	}
	return shaded_fill(sample.r * opacity);
}

fn prim_clip(pr: Prim, p: vec2f) -> f32 {
	if pr.clip == NONE {
		return 1.0;
	}
	let clip = clip_cov(pr.clip, p);
	if clip <= 0.0 {
		discard;
	}
	return clip;
}

fn shade_image(pr: Prim, p: vec2f) -> Shaded {
	let center = pixel_center(p);
	var uv: vec2f;
	var step: vec2f;
	var tile_cov = 1.0;
	if pr.p0.w > 0.5 {
		let local = center - pr.p1.xy;
		let x = image_tile_axis(local.x, pr.p1.z, pr.color.z, pr.color.x);
		let y = image_tile_axis(local.y, pr.p1.w, pr.color.w, pr.color.y);
		tile_cov = x.y * y.y;
		if tile_cov <= 0.0 {
			return shaded_color(vec4f(0.0));
		}
		uv = vec2f(x.x, y.x);
		step = vec2f(1.0) / (pr.p1.zw * g.scale);
	} else {
		uv = pr.p1.xy + (center - pr.rect.xy) / pr.rect.zw * pr.p1.zw;
		step = pr.p1.zw / (pr.rect.zw * g.scale);
	}
	var c = sample_image(uv, pr.p0.z, vec2f(step.x, 0.0), vec2f(0.0, step.y));
	if pr.p0.y > 0.5 {
		c = vec4f(c.r);
	}
	// A patch is an interior piece of one image: the rasterizer partitions
	// its samples. An analytic fringe here would open translucent seams.
	let edge = select(rrect_cov(p, pr.rect, pr.r0, pr.r1, prim_exponent(pr)), 1.0, pr.p0.w < 0.0);
	return shaded_color(c * (tile_cov * pr.p0.x * edge));
}

@fragment
fn fs_prim(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let p = in.p;
	let fp = in.pos.xy - g.viewport;
	let clip = prim_clip(pr, p);
	var s = shaded_color(vec4f(0.0));
	// Not a `switch`: WARP (Windows 10) loses the `scale` and `ink` its cases
	// assign, which filled borders and drew all their sides in one color.
	let kind = prim_kind(pr);
	if kind == 0u {
		s = shade_rrect(pr, p);
	} else if kind == 1u {
		s = shaded_color(shade_shadow(pr, p));
	} else if kind == 2u {
		s = shaded_fill(glyph_texel(pr, pixel_center(p)).r);
	} else if kind == 3u {
		s = Shaded(glyph_texel(pr, pixel_center(p)), 1.0, INK_ALPHA);
	} else if kind == 4u {
		s = shade_image(pr, p);
	} else if kind == 5u {
		let uv = pr.p1.xy + (pixel_center(p) - pr.rect.xy) / pr.rect.zw * pr.p1.zw;
		let c = textureSampleLevel(tex, lin, uv, 0.0);
		let a = select(c.r, c.a, pr.p0.y > 0.5);
		let inside = rrect_cov(p, pr.rect, vec4f(0.0), vec4f(0.0), 2.0);
		s = shaded_fill(a * inside);
	} else if kind == 6u {
		s = shaded_fill(shade_stroke(pr, p));
	} else if kind == 7u {
		s = shaded_fill(edge_cov(shape_sample(pr.extra, p).z * g.scale));
	} else if kind == 8u || kind == 9u {
		s = shade_glyph_effect(pr, pixel_center(p));
	} else if RETAINED_PATHS && kind == 10u {
		s = shaded_fill(path_cov(pr.extra, p, g.scale));
	}
	var out = s.color;
	// Never branch around the paint on something that differs between the
	// pixels of one primitive, such as coverage: WARP merges such a branch
	// wrongly, which left holes in gradient text.
	if s.ink != INK_NONE {
		var paint_position = p;
		if pr.kind == 10u {
			paint_position = mat2x2f(pr.p0.xy, pr.p0.zw) * p + pr.p1.xy;
		}
		let ink = paint(pr, paint_position, fp);
		let inked = select(ink * s.scale, s.color * (ink.a * s.scale), s.ink == INK_ALPHA);
		out = select(vec4f(0.0), inked, s.scale > 0.0);
	}
	return out * clip;
}

// Solid atlas text: the same texels and coverage, without shadow, path,
// gradient and animated-glyph machinery occupying shader registers.
@fragment
fn fs_text(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	let texel = glyph_texel(pr, pixel_center(in.p));
	return select(pr.color * texel.r, texel * pr.color.a, pr.kind == 3u) * clip;
}

// Text over an opaque backing with ClearType glyphs (11) among it
// (`Pipe::TextLcd`, Windows) blends each channel over by its own coverage in
// two passes: `fs_text_lcd_darken` scales the target by one minus the
// coverage channel by channel, `fs_text_lcd_ink` adds the premultiplied ink.
// A8 and color glyphs among them blend as `fs_text` does.

// A text glyph's texel: ClearType and color glyphs from the RGBA atlas.
fn text_lcd_texel(pr: Prim, pc: vec2f) -> vec4f {
	return atlas_texel(pr, pc, pr.kind == 3u || pr.kind == 11u);
}

// The coverage of each color channel, times the ink's alpha.
fn text_lcd_coverage(pr: Prim, texel: vec4f) -> vec3f {
	if pr.kind == 11u {
		return texel.rgb * pr.color.a;
	}
	return vec3f(select(texel.r, texel.a, pr.kind == 3u) * pr.color.a);
}

@fragment
fn fs_text_lcd_darken(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	return vec4f(text_lcd_coverage(pr, text_lcd_texel(pr, pixel_center(in.p))) * clip, 0.0);
}

@fragment
fn fs_text_lcd_ink(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	let texel = text_lcd_texel(pr, pixel_center(in.p));
	if pr.kind == 11u {
		return vec4f(pr.color.rgb * texel.rgb * clip, 0.0);
	}
	return select(pr.color * texel.r, texel * pr.color.a, pr.kind == 3u) * clip;
}

@fragment
fn fs_rect(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	let s = shade_rrect(pr, in.p);
	return select(s.color, pr.color * s.scale, s.ink == INK_FILL) * clip;
}

@fragment
fn fs_shadow(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	return shade_shadow(pr, in.p) * clip;
}

// `shade_shadow` for the two shapes most shadows take, their record passed as
// flat varyings: reading it per fragment and keeping both the blurred and the
// sharp branch costs Adreno several times the shading itself.
struct ShadowSharpOut {
	@builtin(position) pos: vec4f,
	@location(0) @interpolate(perspective, SAMPLING) p: vec2f,
	@location(1) @interpolate(flat) rect: vec4f,
	@location(2) @interpolate(flat) r0: vec4f,
	@location(3) @interpolate(flat) r1: vec4f,
	@location(4) @interpolate(flat) box_rect: vec4f,
	@location(5) @interpolate(flat) box_r0: vec4f,
	@location(6) @interpolate(flat) box_r1: vec4f,
	@location(7) @interpolate(flat) color: vec4f,
	@location(8) @interpolate(flat) flags: vec3f, // (e_shape, e_box, inset)
	@location(9) @interpolate(flat) clip: u32,
};

@vertex
fn vs_shadow_sharp(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> ShadowSharpOut {
	let pr = prims[i];
	let p = pr.quad.xy + quad_corner(v) * pr.quad.zw;
	var o: ShadowSharpOut;
	o.pos = vec4f(to_ndc(p), 0.0, 1.0);
	o.p = p;
	o.rect = pr.rect;
	o.r0 = pr.r0;
	o.r1 = pr.r1;
	o.box_rect = pr.p1;
	o.box_r0 = data[pr.extra];
	o.box_r1 = data[pr.extra + 1u];
	o.color = pr.color;
	o.flags = vec3f(prim_exponent(pr), pr.p0.z, pr.p0.y);
	o.clip = pr.clip;
	return o;
}

@fragment
fn fs_shadow_sharp(in: ShadowSharpOut) -> @location(0) vec4f {
	var clip = 1.0;
	if in.clip != NONE {
		clip = clip_cov(in.clip, in.p);
		if clip <= 0.0 {
			discard;
		}
	}
	let inset = in.flags.z > 0.5;
	let box_cov = rrect_cov(in.p, in.box_rect, in.box_r0, in.box_r1, in.flags.y);
	if (inset && box_cov <= 0.0) || (!inset && box_cov >= 1.0) {
		return vec4f(0.0);
	}
	var shape = 0.0;
	if in.rect.z > 0.0 && in.rect.w > 0.0 {
		shape = rrect_cov(in.p, in.rect, in.r0, in.r1, in.flags.x);
	}
	let cov = select(shape * (1.0 - box_cov), box_cov * (1.0 - shape), inset);
	return in.color * (cov * clip);
}

struct ShadowSimpleOut {
	@builtin(position) pos: vec4f,
	@location(0) @interpolate(perspective, SAMPLING) p: vec2f,
	@location(1) @interpolate(flat) rect: vec4f,
	@location(2) @interpolate(flat) r0: vec4f,
	@location(3) @interpolate(flat) r1: vec4f,
	@location(4) @interpolate(flat) box_rect: vec4f,
	@location(5) @interpolate(flat) box_r0: vec4f,
	@location(6) @interpolate(flat) box_r1: vec4f,
	@location(7) @interpolate(flat) color: vec4f,
	@location(8) @interpolate(flat) params: vec3f, // (sigma, e_shape, e_box)
};

@vertex
fn vs_shadow_simple(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> ShadowSimpleOut {
	let pr = prims[i];
	let p = pr.quad.xy + quad_corner(v) * pr.quad.zw;
	var o: ShadowSimpleOut;
	o.pos = vec4f(to_ndc(p), 0.0, 1.0);
	o.p = p;
	o.rect = pr.rect;
	o.r0 = pr.r0;
	o.r1 = pr.r1;
	o.box_rect = pr.p1;
	o.box_r0 = data[pr.extra];
	o.box_r1 = data[pr.extra + 1u];
	o.color = pr.color;
	o.params = vec3f(pr.p0.x, prim_exponent(pr), pr.p0.z);
	return o;
}

@fragment
fn fs_shadow_simple(in: ShadowSimpleOut) -> @location(0) vec4f {
	let box_cov = rrect_cov(in.p, in.box_rect, in.box_r0, in.box_r1, in.params.z);
	if box_cov >= 1.0 {
		return vec4f(0.0);
	}
	let shape = blurred_rrect(in.p, in.rect, in.r0, in.r1, in.params.y, in.params.x);
	return in.color * (shape * (1.0 - box_cov));
}

// The path itself still uses full coverage; only the clip chain is pathless.
@fragment
fn fs_solid_path(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	return pr.color * path_cov(pr.extra, in.p, g.scale) * clip;
}

@fragment
fn fs_painted_path(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	let cov = path_cov(pr.extra, in.p, g.scale);
	if cov <= 0.0 {
		return vec4f(0.0);
	}
	let paint_position = mat2x2f(pr.p0.xy, pr.p0.zw) * in.p + pr.p1.xy;
	return paint_main(pr, paint_position, in.pos.xy - g.viewport) * (cov * clip);
}

// A borderless painted box: the RRECT/INK_FILL case of fs_prim without
// compiling paths, glyphs, shadows and strokes into each registered paint.
@fragment
fn fs_painted_fill(in: VOut) -> @location(0) vec4f {
	let pr = prims[in.idx];
	let clip = prim_clip(pr, in.p);
	let outer = rrect_cov(in.p, pr.rect, pr.r0, pr.r1, prim_exponent(pr));
	if outer <= 0.0 {
		return vec4f(0.0);
	}
	return paint_main(pr, in.p, in.pos.xy - g.viewport) * outer * clip;
}

@fragment
fn fs_fill(in: FillOut) -> @location(0) vec4f {
	var clip = 1.0;
	if in.clip != NONE {
		clip = clip_cov(in.clip, in.p);
		if clip <= 0.0 {
			discard;
		}
	}
	return in.color * rrect_cov(in.p, in.rect, in.r0, in.r1, in.e) * clip;
}
