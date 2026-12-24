// Full-target filter passes: blit, resample, separable Gaussian, color
// matrix, backdrop extraction, drop-shadow tint/merge and displacement.
// Appended to filter_common.wgsl.

fn copy_pixel(q: vec2i) -> vec4f {
	let origin = select(vec2i(0), vec2i(fp.v[0].xy), fp.mode == 18u);
	return textureLoad(src, q - origin, 0);
}

// Presentation only copies pixels. Keep the large filter shader's register
// requirements out of the full-screen present pass.
@fragment
fn fs_copy(@builtin(position) pos: vec4f) -> @location(0) vec4f {
	return copy_pixel(vec2i(pos.xy));
}

// 1:1 mirrored backdrop extraction shared by `fs_extract_1x` and `fs_filter`.
fn extract_1x_pixel(q: vec2i) -> vec4f {
	let origin = vec2i(fp.v[0].xy);
	let size = vec2i(fp.v[0].zw);
	let extent = vec2i(fp.v[2].xy) - vec2i(1);
	let margin = vec2i(i32(fp.v[1].x));
	let p0 = q - vec2i(fp.v[1].yz);
	let hi = min(extent, margin + size - vec2i(1));
	let inside_x = p0.x >= margin.x && p0.x <= hi.x;
	let inside_y = p0.y >= margin.y && p0.y <= hi.y;
	let m = vec2i(
		mirrored_offset(p0.x, margin.x, extent.x, size.x, inside_x),
		mirrored_offset(p0.y, margin.y, extent.y, size.y, inside_y),
	);
	return textureLoad(src, origin + m, 0);
}

// 1:1 backdrop extraction without downsampling loops or other filter modes
// occupying shader registers.
@fragment
fn fs_extract_1x(@builtin(position) pos: vec4f) -> @location(0) vec4f {
	return extract_1x_pixel(vec2i(pos.xy));
}

// Paired Gaussian taps, symmetric about the center. The planner packs
// two (distance, weight) pairs per row, starting with the innermost.
fn blur_pair(i: i32) -> vec2f {
	let row = fp.v[1 + i / 2];
	return select(row.xy, row.zw, (i & 1) != 0);
}

// A bilinear tap against the used extent, not the larger pooled texture.
// With transparent edges only the fraction inside the raster contributes.
fn blur_tap(p: vec2f, hi: vec2f, inv_dims: vec2f) -> vec4f {
	let at = clamp(p, vec2f(0.5), hi);
	let cov = saturate(1.0 - abs(p - at));
	let color = textureSampleLevel(src, lin, at * inv_dims, 0.0);
	return color * select(cov.x * cov.y, 1.0, (fp.flags & 1u) != 0u);
}

fn gaussian(q: vec2i) -> vec4f {
	let extent = fp.v[0].zw;
	if any(q < vec2i(0)) || any(q >= vec2i(extent)) {
		return vec4f(0.0);
	}
	let pos = vec2f(q) + 0.5;
	let hi = extent - 0.5;
	let inv_dims = 1.0 / vec2f(textureDimensions(src));
	let n = fp.n;
	if n == 1 {
		// Each read covers one quadrant and a share of the center.
		let d = fp.v[1].x;
		let a = vec2f(d, d);
		let b = vec2f(d, -d);
		return 0.25 * (blur_tap(pos - a, hi, inv_dims) + blur_tap(pos + a, hi, inv_dims)
			+ blur_tap(pos - b, hi, inv_dims) + blur_tap(pos + b, hi, inv_dims));
	}
	let axis = fp.v[0].xy;
	let reach = axis * f32(n);
	let interior = all(pos - reach >= vec2f(0.5)) && all(pos + reach <= hi);
	var sum = vec4f(0.0);
	let center = 1 - (n & 1);
	if center != 0 {
		sum = textureLoad(src, q, 0) * fp.v[1].y;
	}
	var i = center;
	while (i <= n / 2) {
		let tap = blur_pair(i);
		let delta = axis * tap.x;
		if interior {
			let lo = textureSampleLevel(src, lin, (pos - delta) * inv_dims, 0.0);
			let high = textureSampleLevel(src, lin, (pos + delta) * inv_dims, 0.0);
			sum += (lo + high) * tap.y;
		} else {
			sum += (blur_tap(pos - delta, hi, inv_dims) + blur_tap(pos + delta, hi, inv_dims)) * tap.y;
		}
		i += 1;
	}
	return sum;
}

fn shadow_over(color: vec4f, alpha: f32, tint: vec4f) -> vec4f {
	return color + tint * (alpha * (1.0 - color.a));
}

fn mirror(x: i32, n: i32) -> i32 {
	if n <= 1 {
		return 0;
	}
	// The reflection repeats the edge texels, so -1 maps like 0.
	let period = 2u * u32(n);
	let m = u32(select(x, ~x, x < 0)) % period;
	return i32(min(m, period - 1u - m));
}

// Flags bit 1: a color matrix folded into this pass (columns v8..v11, bias
// v12) applied to its result, on unpremultiplied values.
fn post(c: vec4f) -> vec4f {
	if (fp.flags & 2u) == 0u {
		return c;
	}
	let m = mat4x4f(fp.v[8], fp.v[9], fp.v[10], fp.v[11]);
	let r = clamp(m * filter_unpremul(c) + fp.v[12], vec4f(0.0), vec4f(1.0));
	return vec4f(r.rgb * r.a, r.a);
}

// Offset in an extraction region of slot texel p along one axis: clamped
// to the slot, then mirrored at the region's edges. `inside`: p lies in the
// region, where the offset is p - margin.
fn mirrored_offset(p: i32, margin: i32, extent: i32, size: i32, inside: bool) -> i32 {
	if inside {
		return p - margin;
	}
	return mirror(clamp(p, 0, extent) - margin, size);
}

// The offsets of slot texels p and p + 1 summed: twice the offset of the
// bilinear tap merging them.
fn merged_offset(p: i32, margin: i32, extent: i32, size: i32, inside: bool) -> i32 {
	if inside {
		return 2 * (p - margin) + 1;
	}
	if size <= 1 {
		return 0;
	}
	let a = clamp(p, 0, extent) - margin;
	let b = clamp(p + 1, 0, extent) - margin;
	// After reflecting the negative axis, the pair is still adjacent
	// unless clamped to the same texel or straddling -1 and 0.
	let first = u32(max(select(a, ~b, a < 0), 0));
	let period = 2u * u32(size);
	let m = first % period;
	// At the period boundary the last and first texels both map to 0.
	let next = min(m + u32(a != b && b != 0), period - 1u);
	return i32(min(m, period - 1u - m) + min(next, period - 1u - next));
}

// One coordinate of a merged extraction tap: region origin plus half the
// sum of the two mirrored offsets.
fn extract_coord(origin: f32, offset: i32, dim: f32) -> f32 {
	return (origin + f32(offset) * 0.5 + 0.5) / dim;
}

@fragment
fn fs_filter(@builtin(position) pos: vec4f) -> @location(0) vec4f {
	let q = vec2i(pos.xy);
	switch fp.mode {
		// COPY
		case 0u: {
			return copy_pixel(q);
		}
		// COPY_OFFSET: v0.xy is the destination's content origin.
		case 18u: {
			return copy_pixel(q);
		}
		// RESAMPLE: v0 = (ratio.xy, offset.xy) in source px, v1.xy = source
		// used extent; flags bit 0 keeps taps inside it (clamp-to-edge).
		case 1u: {
			let dims = vec2f(textureDimensions(src));
			var sp = pos.xy * fp.v[0].xy + fp.v[0].zw;
			if (fp.flags & 1u) != 0u {
				sp = clamp(sp, vec2f(0.5), max(fp.v[1].xy - vec2f(0.5), vec2f(0.5)));
			}
			return post(textureSampleLevel(src, lin, sp / dims, 0.0));
		}
		// BLUR: v0 = (dir.xy, used extent.xy), n = radius. Bit 2
		// composites a shadow behind the unfiltered source in aux.
		case 2u: {
			let shadow = (fp.flags & 4u) != 0u;
			let shift = select(vec2i(0), vec2i(fp.v[6].xy), shadow);
			let blurred = gaussian(q - shift);
			if shadow {
				return post(shadow_over(textureLoad(aux, q, 0), blurred.a, fp.v[7]));
			}
			return post(blurred);
		}
		// Luminance masks multiply luminance by opacity. Premultiplied RGB
		// already carries that product, including antialiased edge pixels.
		// v0.xyz holds the RGB luminance weights.
		case 15u: {
			let color = textureLoad(src, q, 0);
			return vec4f(0.0, 0.0, 0.0, dot(color.rgb, fp.v[0].xyz));
		}
		// MATRIX: v0..v3 = matrix columns, v4 = bias, on unpremultiplied RGBA.
		case 3u: {
			let u = filter_unpremul(textureLoad(src, q, 0));
			let m = mat4x4f(fp.v[0], fp.v[1], fp.v[2], fp.v[3]);
			let r = clamp(m * u + fp.v[4], vec4f(0.0), vec4f(1.0));
			return vec4f(r.rgb * r.a, r.a);
		}
		// EXTRACT: v0 = (region origin.xy, region size.xy) in the source,
		// v1 = (margin, slot origin.xy in the extracted atlas, downsampling
		// factor), v2.xy = slot extent (region plus margins). The margin
		// mirrors the region's edges; past the slot (its guard band) the
		// slot's edge repeats. With a factor f > 1 the target holds the atlas
		// box-filtered by f (each texel the mean of its f x f atlas texels).
		case 4u: {
			let origin = vec2i(fp.v[0].xy);
			let size = vec2i(fp.v[0].zw);
			let f = max(i32(fp.v[1].w), 1);
			let extent = vec2i(fp.v[2].xy) - vec2i(1);
			let margin = vec2i(i32(fp.v[1].x));
			let p0 = q * f - vec2i(fp.v[1].yz);
			// Per axis, a block whose texels all lie inside the region needs
			// no clamping or mirroring (see `mirrored_offset`).
			let last = p0 + vec2i(f - 1);
			let hi = min(extent, margin + size - vec2i(1));
			let inside_x = p0.x >= margin.x && last.x <= hi.x;
			let inside_y = p0.y >= margin.y && last.y <= hi.y;
			if f == 1 {
				return post(extract_1x_pixel(q));
			}
			// A folded color matrix clamps each input separately, so only
			// merge box taps when no matrix is present.
			if (f & 1) == 0 && (fp.flags & 2u) == 0u {
				let dims = vec2f(textureDimensions(src));
				var box = vec4f(0.0);
				let o = vec2f(origin);
				let end = p0.x + f;
				var dy = 0;
				while (dy < f) {
					let sy = merged_offset(p0.y + dy, margin.y, extent.y, size.y, inside_y);
					let v = extract_coord(o.y, sy, dims.y);
					var px = p0.x;
					// Eight taps per iteration so their fetches overlap.
					while (px + 16 <= end) {
						let sx0 = merged_offset(px, margin.x, extent.x, size.x, inside_x);
						let sx1 = merged_offset(px + 2, margin.x, extent.x, size.x, inside_x);
						let sx2 = merged_offset(px + 4, margin.x, extent.x, size.x, inside_x);
						let sx3 = merged_offset(px + 6, margin.x, extent.x, size.x, inside_x);
						let sx4 = merged_offset(px + 8, margin.x, extent.x, size.x, inside_x);
						let sx5 = merged_offset(px + 10, margin.x, extent.x, size.x, inside_x);
						let sx6 = merged_offset(px + 12, margin.x, extent.x, size.x, inside_x);
						let sx7 = merged_offset(px + 14, margin.x, extent.x, size.x, inside_x);
						let c0 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx0, dims.x), v), 0.0);
						let c1 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx1, dims.x), v), 0.0);
						let c2 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx2, dims.x), v), 0.0);
						let c3 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx3, dims.x), v), 0.0);
						let c4 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx4, dims.x), v), 0.0);
						let c5 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx5, dims.x), v), 0.0);
						let c6 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx6, dims.x), v), 0.0);
						let c7 = textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx7, dims.x), v), 0.0);
						box += c0;
						box += c1;
						box += c2;
						box += c3;
						box += c4;
						box += c5;
						box += c6;
						box += c7;
						px += 16;
					}
					while (px < end) {
						let sx = merged_offset(px, margin.x, extent.x, size.x, inside_x);
						box += textureSampleLevel(src, lin, vec2f(extract_coord(o.x, sx, dims.x), v), 0.0);
						px += 2;
					}
					dy += 2;
				}
				return box * (4.0 / f32(f * f));
			}
			var sum = vec4f(0.0);
			var dy = 0;
			while (dy < f) {
				let my = origin.y + mirrored_offset(p0.y + dy, margin.y, extent.y, size.y, inside_y);
				var px = p0.x;
				// Eight taps per iteration so their fetches overlap.
				while (px + 8 <= p0.x + f) {
					let c0 = textureLoad(src, vec2i(origin.x + mirrored_offset(px, margin.x, extent.x, size.x, inside_x), my), 0);
					let c1 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 1, margin.x, extent.x, size.x, inside_x), my), 0);
					let c2 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 2, margin.x, extent.x, size.x, inside_x), my), 0);
					let c3 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 3, margin.x, extent.x, size.x, inside_x), my), 0);
					let c4 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 4, margin.x, extent.x, size.x, inside_x), my), 0);
					let c5 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 5, margin.x, extent.x, size.x, inside_x), my), 0);
					let c6 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 6, margin.x, extent.x, size.x, inside_x), my), 0);
					let c7 = textureLoad(src, vec2i(origin.x + mirrored_offset(px + 7, margin.x, extent.x, size.x, inside_x), my), 0);
					sum += post(c0);
					sum += post(c1);
					sum += post(c2);
					sum += post(c3);
					sum += post(c4);
					sum += post(c5);
					sum += post(c6);
					sum += post(c7);
					px += 8;
				}
				while (px < p0.x + f) {
					sum += post(textureLoad(src, vec2i(origin.x + mirrored_offset(px, margin.x, extent.x, size.x, inside_x), my), 0));
					px += 1;
				}
				dy += 1;
			}
			return sum / f32(f * f);
		}
		// SHADOW: offset, upsample and tint the blurred alpha in aux.
		case 5u: {
			let p = (pos.xy - fp.v[0].xy) * fp.v[0].z;
			let at = clamp(p, vec2f(0.5), fp.v[2].xy - 0.5);
			let cov = saturate(1.0 - abs(p - at));
			let uv = at / vec2f(textureDimensions(aux));
			let a = textureSampleLevel(aux, lin, uv, 0.0).a * cov.x * cov.y;
			return post(shadow_over(textureLoad(src, q, 0), a, fp.v[1]));
		}
		// DISPLACE: v0 = parent->local linear (cols), v1.xy = translation,
		// v2 = local->parent linear (cols), v3 = map rect (local),
		// v4.xyz = per-channel scale (logical px), v5 = (texture origin in
		// parent device px, scale), v6.xy = parent logical origin.
		case 7u: {
			let pdev = fp.v[5].xy + pos.xy;
			let sc = fp.v[5].z;
			let pp = fp.v[6].xy + pdev / sc;
			let inv = mat2x2f(fp.v[0].xy, fp.v[0].zw);
			let lp = inv * pp + fp.v[1].xy;
			let muv = (lp - fp.v[3].xy) / fp.v[3].zw;
			let mp = filter_unpremul(textureSampleLevel(aux, lin, muv, 0.0));
			let off = mp.xy - vec2f(0.5);
			let fwd = mat2x2f(fp.v[2].xy, fp.v[2].zw);
			let dims = vec2f(textureDimensions(src));
			let r = textureSampleLevel(src, lin, (pos.xy + fwd * (off * fp.v[4].x) * sc) / dims, 0.0);
			let gg = textureSampleLevel(src, lin, (pos.xy + fwd * (off * fp.v[4].y) * sc) / dims, 0.0);
			let b = textureSampleLevel(src, lin, (pos.xy + fwd * (off * fp.v[4].z) * sc) / dims, 0.0);
			let a = 1.0 - (1.0 - r.a) * (1.0 - gg.a) * (1.0 - b.a);
			return post(vec4f(r.r, gg.g, b.b, a));
		}
		// FILL: v0 = premultiplied color.
		case 8u: {
			return fp.v[0];
		}
		// SENSE: v0 = (region origin.xy, region size.xy) in the source,
		// v1.x = the request's first texel in the sense row.
		case 20u: {
			return sense(q.x == i32(fp.v[1].x));
		}
		// VIBRANT: the source's alpha (ink coverage) times the backdrop under
		// each texel plus v4.x per channel, clamped, on unpremultiplied
		// values. v0 = the backdrop device px step per source texel along x
		// (xy) and y (zw), v1.xy = the backdrop device px of texel 0's center,
		// v2.xy = backdrop device px to aux texel, v3 = the aux texels of the
		// read region (lo.xy, hi.xy), which reads clamp to.
		case 21u: {
			let ink = textureLoad(src, q, 0).a;
			if ink <= 0.0 {
				return vec4f(0.0);
			}
			let d = fp.v[1].xy + fp.v[0].xy * f32(q.x) + fp.v[0].zw * f32(q.y);
			let t = clamp(vec2i(floor(d + fp.v[2].xy)), vec2i(fp.v[3].xy), vec2i(fp.v[3].zw));
			let under = filter_unpremul(textureLoad(aux, t, 0)).rgb;
			return vec4f(clamp(under + vec3f(fp.v[4].x), vec3f(0.0), vec3f(1.0)) * ink, ink);
		}
		default: {}
	}
	return vec4f(0.0);
}

fn srgb_to_linear_fast(c: vec3f) -> vec3f {
	// Cubic fit of the sRGB transfer (max error ~0.002), avoids per-tap
	// `pow(_, 2.4)`.
	return c * (c * (c * 0.305306011 + 0.682171111) + 0.012522878);
}

// Backdrop statistics (`crate::sense`) of the region `fp.v[0]` of the
// source: the texels at the centers of a grid of at most 16 x 16 cells over
// it, each over the frame's opaque background `fp.v[2].rgb` (what lies
// behind where the source, a backdrop root's content so far, is
// transparent). The first texel holds the mean color (sRGB-encoded) and
// alpha 1; the second the standard deviation and the mean of relative
// luminance (linear light).
fn sense(first: bool) -> vec4f {
	let origin = fp.v[0].xy;
	let size = max(fp.v[0].zw, vec2f(1.0));
	let n = vec2u(min(size, vec2f(16.0)));
	let cell = size / vec2f(n);
	let under = fp.v[2].rgb;
	var color = vec3f(0.0);
	var y = 0.0;
	var y2 = 0.0;
	var j = 0u;
	while (j < n.y) {
		var i = 0u;
		while (i < n.x) {
			let at = origin + floor((vec2f(f32(i), f32(j)) + 0.5) * cell);
			let c = textureLoad(src, vec2i(at), 0);
			let rgb = clamp(c.rgb + under * (1.0 - c.a), vec3f(0.0), vec3f(1.0));
			if first {
				color += rgb;
			} else {
				let l = dot(srgb_to_linear_fast(rgb), vec3f(0.2126, 0.7152, 0.0722));
				y += l;
				y2 += l * l;
			}
			i += 1u;
		}
		j += 1u;
	}
	let count = f32(n.x * n.y);
	if first {
		return vec4f(color / count, 1.0);
	}
	let mean = y / count;
	return vec4f(sqrt(max(y2 / count - mean * mean, 0.0)), mean, 0.0, 1.0);
}
