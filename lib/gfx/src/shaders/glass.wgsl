// Liquid glass (`Filter::Glass`, glass.rs and plan/glass.rs): one
// scissored draw per backdrop region of a batch's atlas. Follows
// shape_math.wgsl, shape_data.wgsl, filter_common.wgsl and
// filter_spatial.wgsl (the region's plane mapping in v5, v6, v8..v13);
// filter_custom.wgsl's entry point calls `filter_main`.
//
// `src` is the sharp atlas, `aux` its wide blur at 1/f resolution, and
// `fp.row` the region's shape (local px). Params:
//   v0 = [k, c, alpha, bow]: detail share, one-sided detail, tint blend,
//        dark mid-tone lift
//   v1 = [tint rgb, g0]: tint (straight sRGB), chroma gain at luma 0
//   v2 = [g1, band, light, lens]: chroma gain slope, lens band (local px),
//        bead strength, lens strength
//   v3 = the region's texels in the atlas [x0, y0, x1, y1]
//   v4 = [f, cap, 0, 0]: the blur's downsampling factor, the face's highest
//        luminance (1: none)

const GLASS_LUMA = vec3f(0.2126, 0.7152, 0.0722);

// The sharp atlas at `device`, clamped into the region.
fn glass_sharp(device: vec2f) -> vec4f {
	let at = clamp(device, fp.v[3].xy + vec2f(0.5), fp.v[3].zw - vec2f(0.5));
	return textureSampleLevel(src, lin, at / vec2f(textureDimensions(src)), 0.0);
}

// The wide blur under `device`, clamped into the region.
fn glass_wide(device: vec2f) -> vec4f {
	let f = fp.v[4].x;
	let at = clamp(device / f, fp.v[3].xy / f + vec2f(0.5), fp.v[3].zw / f - vec2f(0.5));
	return textureSampleLevel(aux, lin, at / vec2f(textureDimensions(aux)), 0.0);
}

// The depth (in bands) whose backdrop shows at depth `u` (in bands) inside
// the edge: the outer third shows the ring at 0.55 (slightly deeper at the
// rim), easing back to itself by 0.76.
fn glass_depth(u: f32) -> f32 {
	if u < 0.38 {
		let rim = max(1.0 - u / 0.14, 0.0);
		return 0.55 + 0.1 * rim * rim;
	}
	return u + (0.55 - u) * (1.0 - smoothstep(0.38, 0.76, u));
}

// The rim's bead of light at depth `d` (local px) inside the edge: peaking
// 0.9 px in, clear of the edge's antialiasing, with a soft tail to about
// 5 px.
fn glass_bead(d: f32) -> f32 {
	let x = (d - 0.9) / 0.85;
	return 0.14 * exp(-x * x) + 0.03 * exp(-max(d - 2.0, 0.0) / 1.2);
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let device = pos.xy;
	let local = spatial_local(device);
	if local.z <= 1e-6 {
		return glass_sharp(device);
	}
	let shape = shape_sample(fp.row, local.xy);
	let depth = max(-shape.z, 0.0);
	var normal = vec2f(0.0);
	var at = device;
	let band = fp.v[2].y;
	if depth < max(band, 16.0) {
		normal = shape_unit(shape.xy);
		if depth < band {
			let u = depth / band;
			let shift = (glass_depth(u) - u) * band * fp.v[2].w;
			let moved = spatial_device(local.xy - normal * shift);
			if moved.z > 1e-6 {
				at = moved.xy;
			}
		}
	}
	let sharp = filter_unpremul(glass_sharp(at));
	let wide = filter_unpremul(glass_wide(at));
	let k = fp.v[0].x;
	let alpha = fp.v[0].z;
	let detail = sharp.rgb - wide.rgb;
	let backdrop = wide.rgb + k * detail + fp.v[0].y * abs(detail);
	let a = mix(wide.a, sharp.a, k);
	let y = dot(backdrop, GLASS_LUMA);
	let chroma = y + (fp.v[1].w + fp.v[2].x * y) * (backdrop - y);
	// The tint lies over the processed backdrop, then the dark mid-tones lift.
	let face = (chroma * (1.0 - alpha) + fp.v[0].w * y * (1.0 - y)) * a;
	var out = vec4f(face + fp.v[1].xyz * alpha, a * (1.0 - alpha) + alpha);
	// Dark glass keeps its face dark enough for light ink, hue kept.
	let luma = dot(out.rgb, GLASS_LUMA);
	let cap = fp.v[4].y * out.a;
	if luma > cap {
		out = vec4f(out.rgb * (cap / luma), out.a);
	}
	// Lit from above: strongest where the edge faces straight up, about half
	// where it faces down, fading around the curves (a quarter at 45°).
	// Past 16 px inside the edge, `glass_bead` is below 3e-7 (< 1/1000 LSB).
	if depth < 16.0 {
		let up = normal.y * normal.y;
		let facing = up * up * select(0.55, 1.0, normal.y < 0.0);
		let light = fp.v[2].z * glass_bead(depth) * facing;
		out = min(out + vec4f(light), vec4f(1.0));
	}
	return vec4f(clamp(out.rgb, vec3f(0.0), vec3f(out.a)), out.a);
}
