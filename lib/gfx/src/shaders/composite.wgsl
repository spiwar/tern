// Layer and backdrop compositing under a 4x4 transform. Appended to common.wgsl.

struct COut {
	@builtin(position) pos: vec4f,
	@location(0) local: vec2f,
	@location(1) @interpolate(flat) idx: u32,
	// `local` again for edge coverage (per sample under MSAA; textures are
	// read at the pixel center `local`).
	@location(2) @interpolate(perspective, SAMPLING) edge: vec2f,
	// Device px from the target's top-left (where clips are evaluated) times
	// w, then w: the quotient is interpolated linearly in screen space without
	// `linear` interpolation, which GLSL ES (the GL backend) lacks.
	@location(3) @interpolate(perspective, SAMPLING) dev: vec3f,
};

fn comp_vertex(c: Comp, v: u32, i: u32) -> COut {
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	// Clip-space position scaled by w so the rasterizer's divide yields the
	// projected point and varyings stay perspective-correct.
	let d = (h.xy - g.origin * h.w) * g.scale;
	var o: COut;
	o.pos = vec4f(d.x / g.size.x * 2.0 - h.w, h.w - d.y / g.size.y * 2.0, 0.0, h.w);
	o.local = lp;
	o.idx = i;
	o.edge = lp;
	o.dev = vec3f(d, h.w);
	return o;
}

@vertex
fn vs_comp(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> COut {
	return comp_vertex(comps[i], v, i);
}

// The pathless pipeline shades like the general one (its fragment stage
// differs in the specialized-out `RETAINED_PATHS`/`SHAPE_CLIPS` only),
// reading the instance record per fragment: on Apple GPUs that costs less
// than passing its seven vectors as flat varyings.
@vertex
fn vs_comp_flat(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> COut {
	return comp_vertex(comps[i], v, i);
}

// Where `lp` lies along a linear mask's axis: 0 at its start, 1 at its end.
fn mask_linear_offset(mask: vec4f, lp: vec2f) -> f32 {
	let d = mask.zw - mask.xy;
	let l2 = dot(d, d);
	return select(0.0, dot(lp - mask.xy, d) / l2, l2 > 0.0);
}

// `t` within the stops of a mask starting over every `span` past its first
// offset; 0 or less: it does not repeat.
fn mask_wrap(t: f32, first: f32, span: f32) -> f32 {
	if span > 0.0 {
		return first + fract((t - first) / span) * span;
	}
	return t;
}

// Alpha at `t` of a mask with `n` stop rows from `base`, the first one's
// offset and alpha in `head`.
fn mask_stops(base: u32, n: u32, head: vec2f, t: f32) -> f32 {
	if t <= head.x {
		return head.y;
	}
	// The first stop at or past t ends the segment. A mask holds a few stops
	// as a rule: up to four, a scan reads fewer rows than a binary search
	// followed by the segment's ends.
	if n <= 4u {
		var s0 = vec4f(head, 0.0, 0.0);
		var i = 1u;
		while (i < n) {
			let s1 = data[base + i];
			if s1.x >= t {
				return stop_mix(s0, s1, t);
			}
			s0 = s1;
			i += 1u;
		}
		return s0.y;
	}
	let i = stop_search(base, 1u, n, t, false);
	if i >= n {
		return data[base + n - 1u].y;
	}
	return stop_mix(data[base + i - 1u], data[base + i], t);
}

fn mask_alpha(c: Comp, lp: vec2f) -> f32 {
	let kind = c.params.w;
	if kind < 0.5 {
		return 1.0;
	}
	var t: f32;
	if kind < 1.5 {
		t = mask_linear_offset(c.mask, lp);
	} else if kind < 2.5 {
		t = length((lp - c.mask.xy) / max(c.mask.zw, vec2f(1e-6)));
	} else {
		t = conic_offset(lp, c.mask.xy, c.mask.z);
	}
	// Stop rows: offset, alpha, repeating flag.
	let base = u32(c.extra.z);
	let n = u32(c.extra.w);
	if n == 0u {
		return 1.0;
	}
	let head = data[base];
	if head.z > 0.5 {
		t = mask_wrap(t, head.x, data[base + n - 1u].x - head.x);
	}
	return mask_stops(base, n, head.xy, t);
}

// Device px per local px along each axis of an upright `c`, limited as
// `shade_comp` limits the reciprocal.
fn upright_scale(c: Comp, inv_w: f32) -> vec2f {
	return min(vec2f(abs(c.m[0].x), abs(c.m[1].y)) * (inv_w * g.scale), vec2f(1e6));
}

// A backdrop can have a ShapeSet of its own even when all its clips are
// rounded boxes. Keep the shape decoder out of both clip-chain walks.
override LOCAL_SHAPES: bool = false;

// Alpha at `t` between stop rows `s0` and `s1`.
fn stop_mix(s0: vec4f, s1: vec4f, t: f32) -> f32 {
	let f = select(1.0, (t - s0.x) / (s1.x - s0.x), s1.x > s0.x);
	return mix(s0.y, s1.y, clamp(f, 0.0, 1.0));
}

// Layer coverage apart from its source texture's footprint and alpha.
fn comp_clip(in: COut, c: Comp, px: f32) -> f32 {
	var cov = 1.0;
	if (SHAPE_CLIPS || LOCAL_SHAPES) && c.shape.z < 0.0 {
		if bitcast<u32>(c.sr0.x) != NONE {
			cov *= edge_cov(shape_sample(bitcast<u32>(c.sr0.x), in.edge).z / px);
		}
		if bitcast<u32>(c.sr0.y) != NONE {
			cov *= clip_cov_at_scale(bitcast<u32>(c.sr0.y), in.edge, 1.0 / px);
		}
	} else if c.shape.z > 0.0 {
		cov *= edge_cov(rrect_sd(in.edge, c.shape, c.sr0, c.sr1, 2.0) / px);
	}
	if bitcast<u32>(c.params.z) != NONE {
		cov *= clip_cov(bitcast<u32>(c.params.z), g.origin + in.dev.xy / in.dev.z / g.scale);
	}
	return cov;
}

// The two source-edge normals transform independently. A single maximum
// footprint makes one pair of edges translucent even when they land exactly
// on pixel boundaries, for example when stretching a raster SVG feImage.
fn comp_source_cov(p: vec2f, rect: vec4f, dx: vec2f, dy: vec2f) -> f32 {
	let h = rect.zw * 0.5;
	let px = max(sqrt(dx * dx + dy * dy), vec2f(1e-6));
	let d = (abs(p - rect.xy - h) - h) / px;
	return edge_cov(length(max(d, vec2f(0.0))) + min(max(d.x, d.y), 0.0));
}

fn comp_color(in: COut, c: Comp, backdrop: bool) -> vec4f {
	// Standalone images share one affine map across all their quads. Use
	// the pixel center for texture sampling even when coverage is per sample.
	if c.params.w < 0.0 {
		let pixel = floor(in.pos.xy) + vec2f(0.5) - g.viewport;
		let texel = c.sr1.xy + c.sr0.xy * pixel.x + c.sr0.zw * pixel.y;
		let dims = vec2f(textureDimensions(tex));
		let sampling = -1.0 - c.params.w;
		if sampling == 1.0 {
			return nearest_texel(texel - c.sr1.zw, dims);
		}
		var lod = 0.0;
		if sampling == 2.0 {
			lod = image_lod(c.sr0.xy, c.sr0.zw);
		}
		// D3D11 filters with eight fractional texel bits. Round once on
		// the shared mip grid, before normalization by different tile
		// sizes can send the same weight to opposite sides of a tie.
		let units = exp2(8.0 - lod);
		let aligned = round(texel * units) / units;
		return textureSampleLevel(tex, lin, (aligned - c.sr1.zw) / dims, lod);
	}
	let p = select(in.local, in.pos.xy - g.viewport, backdrop);
	return textureSampleLevel(tex, lin, (p - c.src.xy) * (c.extra.xy / c.src.zw), 0.0);
}

fn shade_comp(in: COut, c: Comp) -> vec4f {
	let lp = in.local;
	let ep = in.edge;
	// Local px per device px, for anti-aliasing edges under any transform.
	let dx = dpdx(lp);
	let dy = dpdy(lp);
	let px = max(max(length(dx), length(dy)), 1e-6);
	// 0 layer, 1 backdrop, 2 destination-in, 3 backdrop punch. Values
	// from 4 on specify the blend function for the ordinary layer source.
	let raw = u32(c.params.y + 0.5);
	let mode = select(raw, 0u, raw >= 4u);
	let backdrop = mode == 1u || mode == 3u;
	let color = comp_color(in, c, backdrop);
	// A layer without shape or mask takes one branch: in a shader this short,
	// every branch and unused operation on the general path costs
	// measurably. Where `SHAPE_CLIPS` is on, `clip_cov` would inline path
	// and shape coverage a second time (a larger shader, slower for every
	// composite), so clipped layers take the general path there.
	if mode == 0u && c.shape.z == 0.0 && c.params.w < 0.5 && (!SHAPE_CLIPS || bitcast<u32>(c.params.z) == NONE) {
		var cov = comp_source_cov(ep, c.src, dx, dy);
		if !SHAPE_CLIPS && bitcast<u32>(c.params.z) != NONE {
			cov *= clip_cov(bitcast<u32>(c.params.z), g.origin + in.dev.xy / in.dev.z / g.scale);
		}
		return color * (c.params.x * cov);
	}
	// Backdrops are read at the device pixel, without source edges.
	// Destination-in must act on transparent mask pixels, but outside the
	// group's raster footprint or the parent's clip its neutral factor is
	// one, not zero. The raster footprint includes fractional geometry-edge
	// texels; reusing geometric bounds here would leave unmasked fringes.
	// Source edge coverage and composite coverage are distinct.
	let source_cov = select(comp_source_cov(ep, c.src, dx, dy), 1.0, backdrop);
	let cov = select(source_cov, 1.0, mode == 2u) * comp_clip(in, c, px);
	let mask = mask_alpha(c, lp);
	let k = c.params.x * cov * mask;
	// Destination-out before the backdrop's mode-1 composite F·k over the
	// destination D, so the pair leaves F·k + D·(1 - k): the filtered
	// backdrop replaces the unfiltered one under the shape instead of lying
	// over it. Removing p of D makes D's remaining share (1 - p)(1 - k·Fa)
	// equal 1 - k. Zero over an opaque result (Fa = 1), which keeps that
	// case exactly the plain composite.
	let d = 1.0 - k * color.a;
	let punch = select(0.0, clamp(k * (1.0 - color.a) / d, 0.0, 1.0), d > 1e-5);
	let masked = mix(1.0, color.a * source_cov * c.params.x * mask, cov);
	// The per-mode results are selected rather than branched to.
	let alpha = select(punch, masked, mode == 2u);
	return select(color * k, vec4f(0.0, 0.0, 0.0, alpha), mode >= 2u);
}

@fragment
fn fs_comp(in: COut) -> @location(0) vec4f {
	return shade_comp(in, comps[in.idx]);
}

@fragment
fn fs_comp_flat(in: COut) -> @location(0) vec4f {
	return shade_comp(in, comps[in.idx]);
}

@group(2) @binding(0) var blend_dst: texture_2d<f32>;

fn load_blend_dst(in: COut) -> vec4f {
	// This pipeline's viewport offset is the copied rect's origin.
	return textureLoad(blend_dst, vec2i(in.pos.xy) - vec2i(g.viewport), 0);
}

@fragment
fn fs_comp_blend(in: COut) -> @location(0) vec4f {
	let c = comps[in.idx];
	return css_blend_source(u32(c.params.y) - 4u, shade_comp(in, c), load_blend_dst(in));
}

@fragment
fn fs_comp_source_out(in: COut) -> @location(0) vec4f {
	let c = comps[in.idx];
	let src = shade_comp(in, c);
	let px = max(max(length(dpdx(in.local)), length(dpdy(in.local))), 1e-6);
	let cov = comp_clip(in, c, px);
	if cov <= 0.0 {
		discard;
	}
	let dst = load_blend_dst(in);
	return src * (1.0 - dst.a) + dst * (1.0 - cov);
}

struct BlitOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(flat) opacity: f32,
};

@vertex
fn vs_comp_blit(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> BlitOut {
	let c = comps[i];
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	let d = (h.xy - g.origin * h.w) * g.scale;
	var o: BlitOut;
	o.pos = vec4f(d.x / g.size.x * 2.0 - h.w, h.w - d.y / g.size.y * 2.0, 0.0, h.w);
	o.uv = (lp - c.src.xy) / c.src.zw * c.extra.xy;
	o.opacity = c.params.x;
	return o;
}

@fragment
fn fs_comp_blit(in: BlitOut) -> @location(0) vec4f {
	return textureSampleLevel(tex, lin, in.uv, 0.0) * in.opacity;
}

struct CompBackdropOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(perspective, SAMPLING) local: vec2f,
	@location(2) @interpolate(flat) shape: vec4f,
	@location(3) @interpolate(flat) sr0: vec4f,
	@location(4) @interpolate(flat) sr1: vec4f,
	@location(5) @interpolate(flat) params: vec4f, // (opacity, exponent, inv_px, is_shape_set)
};

@vertex
fn vs_comp_backdrop(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> CompBackdropOut {
	let c = comps[i];
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	let inv_w = 1.0 / h.w;
	let d = (h.xy - g.origin * h.w) * g.scale;
	var o: CompBackdropOut;
	o.pos = vec4f(d.x / g.size.x * 2.0 - h.w, h.w - d.y / g.size.y * 2.0, 0.0, h.w);
	o.uv = (d * inv_w - c.src.xy) * (c.extra.xy / c.src.zw);
	o.local = lp;
	let scale = upright_scale(c, inv_w);
	let inv_px = min(scale.x, scale.y);
	if c.shape.z < 0.0 {
		let sidx = bitcast<u32>(c.sr0.x);
		o.shape = data[sidx + 1u];
		o.sr0 = data[sidx + 2u];
		o.sr1 = data[sidx + 3u];
		o.params = vec4f(c.params.x, data[sidx + 4u].x, inv_px, 1.0);
	} else {
		o.shape = c.shape;
		o.sr0 = c.sr0;
		o.sr1 = c.sr1;
		o.params = vec4f(c.params.x, 2.0, inv_px, 0.0);
	}
	return o;
}

@fragment
fn fs_comp_backdrop(in: CompBackdropOut) -> @location(0) vec4f {
	let sd = select(
		rrect_sd(in.local, in.shape, in.sr0, in.sr1, in.params.y),
		shape_rrect_sample(in.local, in.shape, in.sr0, in.sr1, in.params.y).z,
		in.params.w > 0.5,
	);
	let cov = edge_cov(sd * in.params.z);
	return textureSampleLevel(tex, lin, in.uv, 0.0) * (in.params.x * cov);
}

@fragment
fn fs_comp_backdrop_punch(in: CompBackdropOut) -> @location(0) vec4f {
	let color = textureSampleLevel(tex, lin, in.uv, 0.0);
	if color.a >= 1.0 {
		return vec4f(0.0);
	}
	let sd = select(
		rrect_sd(in.local, in.shape, in.sr0, in.sr1, in.params.y),
		shape_rrect_sample(in.local, in.shape, in.sr0, in.sr1, in.params.y).z,
		in.params.w > 0.5,
	);
	let cov = edge_cov(sd * in.params.z);
	let k = in.params.x * cov;
	let d = 1.0 - k * color.a;
	let punch = select(0.0, clamp(k * (1.0 - color.a) / d, 0.0, 1.0), d > 1e-5);
	return vec4f(0.0, 0.0, 0.0, punch);
}

struct CompEdgeBlitOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(perspective, SAMPLING) local: vec2f,
	@location(2) @interpolate(flat) src_ch: vec4f,
	@location(3) @interpolate(flat) inv_px_op: vec3f,
};

@vertex
fn vs_comp_edge_blit(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> CompEdgeBlitOut {
	let c = comps[i];
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	let inv_w = 1.0 / h.w;
	let d = (h.xy - g.origin * h.w) * g.scale;
	var o: CompEdgeBlitOut;
	o.pos = vec4f(d.x / g.size.x * 2.0 - h.w, h.w - d.y / g.size.y * 2.0, 0.0, h.w);
	o.uv = (lp - c.src.xy) / c.src.zw * c.extra.xy;
	o.local = lp;
	let half = c.src.zw * 0.5;
	o.src_ch = vec4f(c.src.xy + half, half);
	o.inv_px_op = vec3f(upright_scale(c, inv_w), c.params.x);
	return o;
}

@fragment
fn fs_comp_edge_blit(in: CompEdgeBlitOut) -> @location(0) vec4f {
	let d = (abs(in.local - in.src_ch.xy) - in.src_ch.zw) * in.inv_px_op.xy;
	let cov = edge_cov(length(max(d, vec2f(0.0))) + min(max(d.x, d.y), 0.0));
	return textureSampleLevel(tex, lin, in.uv, 0.0) * (in.inv_px_op.z * cov);
}

struct CompRRectOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(perspective, SAMPLING) local: vec2f,
	@location(2) @interpolate(perspective, SAMPLING) clip_p: vec2f,
	@location(3) @interpolate(flat) shape: vec4f,
	@location(4) @interpolate(flat) sr0: vec4f,
	@location(5) @interpolate(flat) sr1: vec4f,
	@location(6) @interpolate(flat) src_ch: vec4f,
	@location(7) @interpolate(flat) params: vec4f, // (opacity, exponent, shape_inv_px, is_shape_set)
	@location(8) @interpolate(flat) src_scale: vec2f,
};

@vertex
fn vs_comp_rrect(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> CompRRectOut {
	let c = comps[i];
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	let inv_w = 1.0 / h.w;
	let d = (h.xy - g.origin * h.w) * g.scale;
	var o: CompRRectOut;
	o.pos = vec4f(d.x / g.size.x * 2.0 - h.w, h.w - d.y / g.size.y * 2.0, 0.0, h.w);
	o.uv = (lp - c.src.xy) / c.src.zw * c.extra.xy;
	o.local = lp;
	let half = c.src.zw * 0.5;
	o.src_ch = vec4f(c.src.xy + half, half);
	o.src_scale = upright_scale(c, inv_w);
	let clip = bitcast<u32>(c.params.z);
	if clip != NONE {
		o.clip_p = h.xy * inv_w;
		o.shape = data[clip];
		o.sr0 = data[clip + 1u];
		o.sr1 = data[clip + 2u];
		o.params = vec4f(c.params.x, data[clip + 3u].w, g.scale, 0.0);
	} else {
		o.clip_p = lp;
		let inv_px = min(o.src_scale.x, o.src_scale.y);
		if c.shape.z < 0.0 {
			let sidx = bitcast<u32>(c.sr0.x);
			o.shape = data[sidx + 1u];
			o.sr0 = data[sidx + 2u];
			o.sr1 = data[sidx + 3u];
			o.params = vec4f(c.params.x, data[sidx + 4u].x, inv_px, 1.0);
		} else {
			o.shape = c.shape;
			o.sr0 = c.sr0;
			o.sr1 = c.sr1;
			o.params = vec4f(c.params.x, 2.0, inv_px, 0.0);
		}
	}
	return o;
}

@fragment
fn fs_comp_rrect(in: CompRRectOut) -> @location(0) vec4f {
	let sd = (abs(in.local - in.src_ch.xy) - in.src_ch.zw) * in.src_scale;
	let src_cov = edge_cov(length(max(sd, vec2f(0.0))) + min(max(sd.x, sd.y), 0.0));
	let r_sd = select(
		rrect_sd(in.clip_p, in.shape, in.sr0, in.sr1, in.params.y),
		shape_rrect_sample(in.clip_p, in.shape, in.sr0, in.sr1, in.params.y).z,
		in.params.w > 0.5,
	);
	let r_cov = edge_cov(r_sd * in.params.z);
	return textureSampleLevel(tex, lin, in.uv, 0.0) * (in.params.x * src_cov * r_cov);
}

struct LinearMaskOut {
	@builtin(position) pos: vec4f,
	@location(0) uv: vec2f,
	@location(1) @interpolate(perspective, SAMPLING) lp: vec2f,
	@location(2) @interpolate(flat) opacity: f32,
	@location(3) @interpolate(flat) stops: vec2u,
	@location(4) @interpolate(flat) head: vec3f,
	@location(5) @interpolate(flat) solid: vec2f,
	@location(6) @interpolate(flat) mask: vec4f,
};

@vertex
fn vs_comp_linear_mask(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> LinearMaskOut {
	let c = comps[i];
	let corner = vec2f(f32(v & 1u), f32(v >> 1u));
	let lp = c.quad.xy + corner * c.quad.zw;
	let h = c.m * vec4f(lp, 0.0, 1.0);
	let d_pos = (h.xy - g.origin * h.w) * g.scale;
	let base = u32(c.extra.z);
	let n = u32(c.extra.w);
	var o: LinearMaskOut;
	o.pos = vec4f(d_pos.x / g.size.x * 2.0 - h.w, h.w - d_pos.y / g.size.y * 2.0, 0.0, h.w);
	o.uv = (lp - c.src.xy) / c.src.zw * c.extra.xy;
	o.lp = lp;
	o.mask = c.mask;
	o.opacity = c.params.x;
	o.stops = vec2u(base, n);
	if n == 0u {
		o.head = vec3f(0.0, 1.0, 0.0);
		o.solid = vec2f(-1e30, 1e30);
	} else {
		let head = data[base];
		let span = select(0.0, data[base + n - 1u].x - head.x, head.z > 0.5);
		o.head = vec3f(head.x, head.y, max(span, 0.0));
		var best_lo = 1.0;
		var best_hi = -1.0;
		var run_lo = 0.0;
		var run_hi = 0.0;
		var in_run = false;
		let limit = min(n, 32u);
		var j = 0u;
		while (j < limit) {
			let s = data[base + j];
			if s.y >= 1.0 {
				if !in_run {
					run_lo = s.x;
					in_run = true;
				}
				run_hi = s.x;
				if run_hi - run_lo > best_hi - best_lo {
					best_lo = run_lo;
					best_hi = run_hi;
				}
			} else {
				in_run = false;
			}
			j += 1u;
		}
		o.solid = vec2f(best_lo, best_hi);
	}
	return o;
}

@fragment
fn fs_comp_linear_mask(in: LinearMaskOut) -> @location(0) vec4f {
	let color = textureSampleLevel(tex, lin, in.uv, 0.0);
	let t = mask_wrap(mask_linear_offset(in.mask, in.lp), in.head.x, in.head.z);
	if t > in.solid.x && t < in.solid.y {
		return color * in.opacity;
	}
	return color * (in.opacity * mask_stops(in.stops.x, in.stops.y, in.head.xy, t));
}
