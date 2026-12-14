/* Functions useful for debugging:

// A heat map color for debugging (blue -> cyan -> green -> yellow -> red).
fn heat_map_color(value: f32, minValue: f32, maxValue: f32, position: vec2<f32>) -> vec4<f32> {
    // Normalize value to 0-1 range
    let t = clamp((value - minValue) / (maxValue - minValue), 0.0, 1.0);

    // Heat map color calculation
    let r = t * t;
    let g = 4.0 * t * (1.0 - t);
    let b = (1.0 - t) * (1.0 - t);
    let heat_color = vec3<f32>(r, g, b);

    // Create a checkerboard pattern (black and white)
    let sum = floor(position.x / 3) + floor(position.y / 3);
    let is_odd = fract(sum * 0.5); // 0.0 for even, 0.5 for odd
    let checker_value = is_odd * 2.0; // 0.0 for even, 1.0 for odd
    let checker_color = vec3<f32>(checker_value);

    // Determine if value is in range (1.0 if in range, 0.0 if out of range)
    let in_range = step(minValue, value) * step(value, maxValue);

    // Mix checkerboard and heat map based on whether value is in range
    let final_color = mix(checker_color, heat_color, in_range);

    return vec4<f32>(final_color, 1.0);
}

*/

// Contrast and gamma correction adapted from https://github.com/microsoft/terminal/blob/1283c0f5b99a2961673249fa77c6b986efb5086c/src/renderer/atlas/dwrite.hlsl
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
fn color_brightness(color: vec3<f32>) -> f32 {
    // REC. 601 luminance coefficients for perceived brightness
    return dot(color, vec3<f32>(0.30, 0.59, 0.11));
}

fn light_on_dark_contrast(enhancedContrast: f32, color: vec3<f32>) -> f32 {
    let brightness = color_brightness(color);
    let multiplier = saturate(4.0 * (0.75 - brightness));
    return enhancedContrast * multiplier;
}

fn enhance_contrast(alpha: f32, k: f32) -> f32 {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

fn enhance_contrast3(alpha: vec3<f32>, k: f32) -> vec3<f32> {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

fn apply_alpha_correction(a: f32, b: f32, g: vec4<f32>) -> f32 {
    let brightness_adjustment = g.x * b + g.y;
    let correction = brightness_adjustment * a + (g.z * b + g.w);
    return a + a * (1.0 - a) * correction;
}

fn apply_alpha_correction3(a: vec3<f32>, b: vec3<f32>, g: vec4<f32>) -> vec3<f32> {
    let brightness_adjustment = g.x * b + g.y;
    let correction = brightness_adjustment * a + (g.z * b + g.w);
    return a + a * (1.0 - a) * correction;
}

fn apply_contrast_and_gamma_correction(sample: f32, color: vec3<f32>, enhanced_contrast_factor: f32, gamma_ratios: vec4<f32>) -> f32 {
    let enhanced_contrast = light_on_dark_contrast(enhanced_contrast_factor, color);
    let brightness = color_brightness(color);

    let contrasted = enhance_contrast(sample, enhanced_contrast);
    return apply_alpha_correction(contrasted, brightness, gamma_ratios);
}

fn apply_contrast_and_gamma_correction3(sample: vec3<f32>, color: vec3<f32>, enhanced_contrast_factor: f32, gamma_ratios: vec4<f32>) -> vec3<f32> {
    let enhanced_contrast = light_on_dark_contrast(enhanced_contrast_factor, color);

    let contrasted = enhance_contrast3(sample, enhanced_contrast);
    return apply_alpha_correction3(contrasted, color, gamma_ratios);
}

struct GlobalParams {
    viewport_size: vec2<f32>,
    path_paint_base: u32,
    path_curve_base: u32,
    depth_scale: f32,
    quad_count: u32,
    premultiplied_alpha: u32,
    pad: u32,
}

struct GammaParams {
    gamma_ratios: vec4<f32>,
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    pad: u32,
}

@group(0) @binding(0) var<uniform> globals: GlobalParams;
@group(0) @binding(1) var<uniform> gamma_params: GammaParams;
@group(2) @binding(0) var t_sprite: texture_2d<f32>;
@group(2) @binding(1) var s_sprite: sampler;

const M_PI_F: f32 = 3.1415926;
const GRAYSCALE_FACTORS: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

const SIMPLE_PRIMITIVE_FLAG: u32 = 0x80000000u;
const ROUNDED_MASK_FLAG: u32 = 0x40000000u;
const PRIMITIVE_ID_MASK: u32 = 0x3fffffffu;

struct Bounds {
    origin: vec2<f32>,
    size: vec2<f32>,
}

struct Corners {
    top_left: f32,
    top_right: f32,
    bottom_right: f32,
    bottom_left: f32,
}

struct ContentMask {
    bounds: Bounds,
    corner_radii: Corners,
    corner_smoothing: f32,
    pad: f32,
}

fn corners_to_vec4(corners: Corners) -> vec4<f32> {
    return vec4<f32>(corners.top_left, corners.top_right, corners.bottom_right,
        corners.bottom_left);
}

fn vec4_to_corners(corners: vec4<f32>) -> Corners {
    return Corners(corners.x, corners.y, corners.z, corners.w);
}

struct Edges {
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
}

struct Hsla {
    h: f32,
    s: f32,
    l: f32,
    a: f32,
}

struct LinearColorStop {
    color: Hsla,
    percentage: f32,
}

struct Background {
    // 0u is Solid
    // 1u is LinearGradient
    // 2u is PatternSlash
    // 3u is Checkerboard
    tag: u32,
    // 0u is sRGB color
    // 1u is Oklab color
    color_space: u32,
    solid: Hsla,
    gradient_angle_or_pattern_height: f32,
    colors: array<LinearColorStop, 2>,
    pad: u32,
}

struct AtlasTextureId {
    index: u32,
    kind: u32,
}

struct AtlasBounds {
    origin: vec2<i32>,
    size: vec2<i32>,
}

struct AtlasTile {
    texture_id: AtlasTextureId,
    tile_id: u32,
    padding: u32,
    bounds: AtlasBounds,
}

struct TransformationMatrix {
    rotation_scale: mat2x2<f32>,
    translation: vec2<f32>,
}

fn to_device_position_impl(position: vec2<f32>) -> vec4<f32> {
    let device_position = position / globals.viewport_size * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return vec4<f32>(device_position, 0.0, 1.0);
}

fn to_device_position(unit_vertex: vec2<f32>, bounds: Bounds) -> vec4<f32> {
    let position = unit_vertex * vec2<f32>(bounds.size) + bounds.origin;
    return to_device_position_impl(position);
}

fn to_device_position_transformed(unit_vertex: vec2<f32>, bounds: Bounds, transform: TransformationMatrix) -> vec4<f32> {
    let position = unit_vertex * vec2<f32>(bounds.size) + bounds.origin;
    //Note: Rust side stores it as row-major, so transposing here
    let transformed = transpose(transform.rotation_scale) * position + transform.translation;
    return to_device_position_impl(transformed);
}

fn to_tile_position(unit_vertex: vec2<f32>, tile: AtlasTile) -> vec2<f32> {
  let atlas_size = vec2<f32>(textureDimensions(t_sprite, 0));
  return (vec2<f32>(tile.bounds.origin) + unit_vertex * vec2<f32>(tile.bounds.size)) / atlas_size;
}

fn distance_from_clip_rect_impl(position: vec2<f32>, clip_bounds: Bounds) -> vec4<f32> {
    let tl = position - clip_bounds.origin;
    let br = clip_bounds.origin + clip_bounds.size - position;
    return vec4<f32>(tl.x, br.x, tl.y, br.y);
}

fn distance_from_clip_rect_transformed(unit_vertex: vec2<f32>, bounds: Bounds, clip_bounds: Bounds, transform: TransformationMatrix) -> vec4<f32> {
    let position = unit_vertex * vec2<f32>(bounds.size) + bounds.origin;
    let transformed = transpose(transform.rotation_scale) * position + transform.translation;
    return distance_from_clip_rect_impl(transformed, clip_bounds);
}

struct ClippedVertex {
    position: vec2<f32>,
    // The corner as a fraction of the original bounds.
    unit_vertex: vec2<f32>,
}

fn clip_to_mask(unit_vertex: vec2<f32>, bounds: Bounds, mask: Bounds) -> ClippedVertex {
    let origin = max(bounds.origin, mask.origin);
    let corner = min(bounds.origin + bounds.size, mask.origin + mask.size);
    let size = max(corner - origin, vec2<f32>(0.0));

    var result: ClippedVertex;
    result.position = origin + unit_vertex * size;
    result.unit_vertex = (result.position - bounds.origin) / bounds.size;
    return result;
}

// https://gamedev.stackexchange.com/questions/92015/optimized-linear-to-srgb-glsl
fn srgb_to_linear(srgb: vec3<f32>) -> vec3<f32> {
    let cutoff = srgb < vec3<f32>(0.04045);
    let higher = pow((srgb + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    let lower = srgb / vec3<f32>(12.92);
    return select(higher, lower, cutoff);
}

fn srgb_to_linear_component(a: f32) -> f32 {
    let cutoff = a < 0.04045;
    let higher = pow((a + 0.055) / 1.055, 2.4);
    let lower = a / 12.92;
    return select(higher, lower, cutoff);
}

fn linear_to_srgb(linear: vec3<f32>) -> vec3<f32> {
    let cutoff = linear < vec3<f32>(0.0031308);
    let higher = vec3<f32>(1.055) * pow(linear, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    let lower = linear * vec3<f32>(12.92);
    return select(higher, lower, cutoff);
}

/// Convert a linear color to sRGBA space.
fn linear_to_srgba(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(linear_to_srgb(color.rgb), color.a);
}

/// Convert a sRGBA color to linear space.
fn srgba_to_linear(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(srgb_to_linear(color.rgb), color.a);
}

/// Hsla to sRGBA conversion.
fn hsla_to_rgba(hsla: Hsla) -> vec4<f32> {
    let h = hsla.h * 6.0; // Now, it's an angle but scaled in [0, 6) range
    let s = hsla.s;
    let l = hsla.l;
    let a = hsla.a;

    let c = (1.0 - abs(2.0 * l - 1.0)) * s;
    let x = c * (1.0 - abs(h % 2.0 - 1.0));
    let m = l - c / 2.0;
    var color = vec3<f32>(m);

    if (h >= 0.0 && h < 1.0) {
        color.r += c;
        color.g += x;
    } else if (h >= 1.0 && h < 2.0) {
        color.r += x;
        color.g += c;
    } else if (h >= 2.0 && h < 3.0) {
        color.g += c;
        color.b += x;
    } else if (h >= 3.0 && h < 4.0) {
        color.g += x;
        color.b += c;
    } else if (h >= 4.0 && h < 5.0) {
        color.r += x;
        color.b += c;
    } else {
        color.r += c;
        color.b += x;
    }

    return vec4<f32>(color, a);
}

/// Convert a linear sRGB to Oklab space.
/// Reference: https://bottosson.github.io/posts/oklab/#converting-from-linear-srgb-to-oklab
fn linear_srgb_to_oklab(color: vec4<f32>) -> vec4<f32> {
	let l = 0.4122214708 * color.r + 0.5363325363 * color.g + 0.0514459929 * color.b;
	let m = 0.2119034982 * color.r + 0.6806995451 * color.g + 0.1073969566 * color.b;
	let s = 0.0883024619 * color.r + 0.2817188376 * color.g + 0.6299787005 * color.b;

	let l_ = pow(l, 1.0 / 3.0);
	let m_ = pow(m, 1.0 / 3.0);
	let s_ = pow(s, 1.0 / 3.0);

	return vec4<f32>(
		0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
		1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
		0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
		color.a
	);
}

/// Convert an Oklab color to linear sRGB space.
fn oklab_to_linear_srgb(color: vec4<f32>) -> vec4<f32> {
	let l_ = color.r + 0.3963377774 * color.g + 0.2158037573 * color.b;
	let m_ = color.r - 0.1055613458 * color.g - 0.0638541728 * color.b;
	let s_ = color.r - 0.0894841775 * color.g - 1.2914855480 * color.b;

	let l = l_ * l_ * l_;
	let m = m_ * m_ * m_;
	let s = s_ * s_ * s_;

	return vec4<f32>(
		4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
		-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
		-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
		color.a
	);
}

fn over(below: vec4<f32>, above: vec4<f32>) -> vec4<f32> {
    let alpha = above.a + below.a * (1.0 - above.a);
    let premultiplied = above.rgb * above.a + below.rgb * below.a * (1.0 - above.a);
    return vec4<f32>(premultiplied / select(alpha, 1.0, alpha == 0.0), alpha);
}

// Selects corner radius based on quadrant.
fn pick_corner_radius(center_to_point: vec2<f32>, radii: Corners) -> f32 {
    if (center_to_point.x < 0.0) {
        if (center_to_point.y < 0.0) {
            return radii.top_left;
        } else {
            return radii.bottom_left;
        }
    } else {
        if (center_to_point.y < 0.0) {
            return radii.top_right;
        } else {
            return radii.bottom_right;
        }
    }
}

// Signed distance of the point to the quad's border - positive outside the
// border, and negative inside.
//
// See comments on similar code using `quad_sdf_impl` in `fs_quad` for
// explanation.
fn content_mask_alpha(point: vec2<f32>, mask: ContentMask) -> f32 {
    if (mask.corner_radii.top_left == 0.0 && mask.corner_radii.top_right == 0.0 &&
        mask.corner_radii.bottom_right == 0.0 && mask.corner_radii.bottom_left == 0.0) {
        return 1.0;
    }
    return saturate(0.5 - rounded_rect_sdf(point, mask.bounds, mask.corner_radii,
                                           mask.corner_smoothing));
}

fn rounded_rect_sdf(point: vec2<f32>, bounds: Bounds, corner_radii: Corners,
                    corner_smoothing: f32) -> f32 {
    if (corner_smoothing <= 0.0) {
        return quad_sdf(point, bounds, corner_radii);
    }
    return smooth_rect_sdf(point, bounds, corner_radii, corner_smoothing);
}

fn quad_sdf(point: vec2<f32>, bounds: Bounds, corner_radii: Corners) -> f32 {
    let half_size = bounds.size / 2.0;
    let center = bounds.origin + half_size;
    let center_to_point = point - center;
    let corner_radius = pick_corner_radius(center_to_point, corner_radii);
    let corner_to_point = abs(center_to_point) - half_size;
    let corner_center_to_point = corner_to_point + corner_radius;
    return quad_sdf_impl(corner_center_to_point, corner_radius);
}

fn quad_sdf_impl(corner_center_to_point: vec2<f32>, corner_radius: f32) -> f32 {
    if (corner_radius == 0.0) {
        // Fast path for unrounded corners.
        return max(corner_center_to_point.x, corner_center_to_point.y);
    } else {
        // Signed distance of the point from a quad that is inset by corner_radius.
        // It is negative inside this quad, and positive outside.
        let signed_distance_to_inset_quad =
            // 0 inside the inset quad, and positive outside.
            length(max(vec2<f32>(0.0), corner_center_to_point)) +
            // 0 outside the inset quad, and negative inside.
            min(0.0, max(corner_center_to_point.x, corner_center_to_point.y));

        return signed_distance_to_inset_quad - corner_radius;
    }
}

// Abstract away the final color transformation based on the
// target alpha compositing mode.
fn blend_color(color: vec4<f32>, alpha_factor: f32) -> vec4<f32> {
    let alpha = color.a * alpha_factor;
    let multiplier = select(1.0, alpha, globals.premultiplied_alpha != 0u);
    return vec4<f32>(color.rgb * multiplier, alpha);
}


struct PreparedBackground {
    color0: vec4<f32>,
    color1: vec4<f32>,
    tag: u32,
}

fn prepare_background(background: Background) -> PreparedBackground {
    var result: PreparedBackground;
    result.tag = background.tag;
    result.color1 = vec4<f32>(0.0);

    if (background.tag == 1u) {
        // `hsla_to_rgba` returns sRGB, which `ColorSpace::Srgb` mixes as it is.
        // Converting the endpoints to Oklab once avoids converting at every
        // stop evaluation.
        result.color0 = hsla_to_rgba(background.colors[0].color);
        result.color1 = hsla_to_rgba(background.colors[1].color);
        if (background.color_space == 1u) {
            result.color0 = linear_srgb_to_oklab(srgba_to_linear(result.color0));
            result.color1 = linear_srgb_to_oklab(srgba_to_linear(result.color1));
        }
    } else {
        result.color0 = hsla_to_rgba(background.solid);
    }

    return result;
}

// Ordered (Bayer 4x4) dither threshold, remapped to [-1, +1].
fn dither_offset(position: vec2<f32>) -> f32 {
    let cell = vec2<u32>(position) & vec2<u32>(3u);
    let z = cell.x ^ cell.y;
    let threshold = ((z & 1u) << 3u)
        | ((cell.y & 1u) << 2u)
        | (z & 2u)
        | ((cell.y & 2u) >> 1u);
    return (f32(threshold) + 0.5) * (1.0 / 8.0) - 1.0;
}

fn background_color(prepared: PreparedBackground, background: Background, bounds: Bounds,
    position: vec2<f32>) -> vec4<f32> {
    var color = prepared.color0;
    if (prepared.tag == 0u) {
        return color;
    }

    switch (prepared.tag) {
        case 1u: {
            // -90 degrees to match the CSS gradient angle.
            let radians = (background.gradient_angle_or_pattern_height % 360.0 - 90.0)
                * M_PI_F / 180.0;
            var direction = vec2<f32>(cos(radians), sin(radians));

            // Expand the short side to be the same as the long side
            if (bounds.size.x > bounds.size.y) {
                direction.y *= bounds.size.y / bounds.size.x;
            } else {
                direction.x *= bounds.size.x / bounds.size.y;
            }

            let extent = select(bounds.size.y, bounds.size.x, abs(direction.x) > abs(direction.y));
            let direction_length = length(direction);
            let span = background.colors[1].percentage - background.colors[0].percentage;
            // The half-extent term is exactly half of `extent`, so the
            // position-independent part reduces to this.
            let offset = 0.5 - background.colors[0].percentage;

            // t = dot(position - center, gradient.xy) + gradient.z
            var gradient = vec3<f32>(0.0);
            if (direction_length != 0.0 && extent != 0.0) {
                if (span == 0.0) {
                    const STEP: f32 = 1e30;
                    gradient = vec3<f32>(direction / (direction_length * extent) * STEP, offset * STEP);
                } else {
                    gradient = vec3<f32>(direction / (direction_length * extent * span), offset / span);
                }
            }
            let center = bounds.origin + bounds.size * 0.5;
            let t = saturate(dot(position - center, gradient.xy) + gradient.z);
            color = mix(prepared.color0, prepared.color1, t);
            if (background.color_space == 1u) {
                color = linear_to_srgba(oklab_to_linear_srgb(color));
            }

            // Dither to reduce banding in gradients (especially dark/alpha).
            let dither = dither_offset(position);
            color = vec4<f32>(color.rgb + dither * 1.0 / 255.0, color.a + dither * 1.5 / 255.0);
        }
        case 2u: {
            // pattern slash
            let pattern_height_encoded = background.gradient_angle_or_pattern_height;
            let pattern_width = (pattern_height_encoded / 65535.0) / 255.0;
            let pattern_interval = (pattern_height_encoded % 65535.0) / 255.0;
            let pattern_height = pattern_width + pattern_interval;
            // Only the rotated x coordinate is used, and multiplying by the
            // rotation reduces it to dot(v, vec2(cos a, sin a)).
            let stripe_angle = M_PI_F / 4.0;
            let stripe_direction = vec2<f32>(cos(stripe_angle), sin(stripe_angle));
            let pattern_period = pattern_height * sin(stripe_angle);
            let threshold = pattern_period * (pattern_width / pattern_height) / 2.0;
            let pattern = dot(position - bounds.origin, stripe_direction) % pattern_period;
            let distance = min(pattern, pattern_period - pattern) - threshold;
            color.a *= saturate(0.5 - distance);
        }
        case 3u: {
            // checkerboard
            let cell_size = background.gradient_angle_or_pattern_height;
            let relative_position = position - bounds.origin;
            let x_index = floor(relative_position.x / cell_size);
            let y_index = floor(relative_position.y / cell_size);
            color.a *= saturate((x_index + y_index) % 2.0);
        }
        default: {}
    }

    return color;
}

// --- quads --- //

struct Quad {
    order: u32,
    border_style: u32,
    bounds: Bounds,
    content_mask: ContentMask,
    background: Background,
    border_color: Hsla,
    corner_radii: Corners,
    border_widths: Edges,
    corner_smoothing: f32,
    pad: u32,
}

fn has_rounded_corners(corner_radii: Corners) -> bool {
    return corner_radii.top_left != 0.0
        || corner_radii.top_right != 0.0
        || corner_radii.bottom_right != 0.0
        || corner_radii.bottom_left != 0.0;
}

fn has_border(border_widths: Edges) -> bool {
    return border_widths.top != 0.0
        || border_widths.right != 0.0
        || border_widths.bottom != 0.0
        || border_widths.left != 0.0;
}

fn is_shaped(quad: Quad) -> bool {
    return has_rounded_corners(quad.corner_radii) || has_border(quad.border_widths);
}

const CULLED_POSITION: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);

fn quad_depth(quad_id: u32) -> f32 {
    return saturate(f32(quad_id + 1u) * globals.depth_scale);
}

// Opaque rectangles are drawn by the opaque pass instead of the quad pass.
fn is_opaque_rectangle(quad: Quad) -> bool {
    return quad.background.tag == 0u
        && quad.background.solid.a >= 1.0
        && !has_rounded_corners(quad.corner_radii)
        && !has_border(quad.border_widths)
        && !has_rounded_corners(quad.content_mask.corner_radii);
}

struct QuadVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) border_color: vec4<f32>,
    @location(1) @interpolate(flat) quad_id: u32,
    // Inter-stage values can't be structs, so `PreparedBackground` is flattened.
    @location(2) @interpolate(flat) background_color0: vec4<f32>,
    @location(3) @interpolate(flat) background_color1: vec4<f32>,
    @location(4) @interpolate(flat) background_tag: u32,
    // What the fragment stage needs of the instance, so that it doesn't read the
    // instance again for every pixel: where instances travel in a texture, that is a
    // dozen texel fetches a pixel, the costliest thing a frame does on a mobile GPU.
    @location(5) @interpolate(flat) bounds: vec4<f32>,
    @location(6) @interpolate(flat) corner_radii: vec4<f32>,
    @location(7) @interpolate(flat) border_widths: vec4<f32>,
    // The gradient angle or pattern height, and the two color stops' percentages.
    @location(8) @interpolate(flat) background_params: vec3<f32>,
    // The background's color space and the border style.
    @location(9) @interpolate(flat) styles: vec2<u32>,
    @location(10) @interpolate(flat) corner_smoothing: f32,
}

@vertex
fn vs_quad(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> QuadVarying {
    let quad = load_quad(instance_id);

    var out = QuadVarying();
    if (is_opaque_rectangle(quad)) {
        out.position = CULLED_POSITION;
        return out;
    }

    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let clipped = clip_to_mask(unit_vertex, quad.bounds, quad.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    out.position.z = quad_depth(instance_id);

    out.border_color = hsla_to_rgba(quad.border_color);
    let simple = !is_shaped(quad) && quad.background.tag == 0u
        && !has_rounded_corners(quad.content_mask.corner_radii);
    out.quad_id = instance_id | select(0u, SIMPLE_PRIMITIVE_FLAG, simple)
        | select(0u, ROUNDED_MASK_FLAG, has_rounded_corners(quad.content_mask.corner_radii));
    let background = prepare_background(quad.background);
    out.background_color0 = background.color0;
    out.background_color1 = background.color1;
    out.background_tag = background.tag;
    out.bounds = vec4<f32>(quad.bounds.origin, quad.bounds.size);
    out.corner_radii = corners_to_vec4(quad.corner_radii);
    out.border_widths = vec4<f32>(quad.border_widths.top, quad.border_widths.right,
        quad.border_widths.bottom, quad.border_widths.left);
    out.background_params = vec3<f32>(quad.background.gradient_angle_or_pattern_height,
        quad.background.colors[0].percentage, quad.background.colors[1].percentage);
    out.styles = vec2<u32>(quad.background.color_space, quad.border_style);
    out.corner_smoothing = quad.corner_smoothing;
    return out;
}

@fragment
fn fs_quad(input: QuadVarying) -> @location(0) vec4<f32> {
    if ((input.quad_id & SIMPLE_PRIMITIVE_FLAG) != 0u) {
        return blend_color(input.background_color0, 1.0);
    }

    var quad: Quad;
    quad.bounds = Bounds(input.bounds.xy, input.bounds.zw);
    quad.corner_radii = vec4_to_corners(input.corner_radii);
    quad.border_widths = Edges(input.border_widths.x, input.border_widths.y,
        input.border_widths.z, input.border_widths.w);
    quad.border_style = input.styles.y;
    quad.background.tag = input.background_tag;
    quad.background.color_space = input.styles.x;
    quad.background.gradient_angle_or_pattern_height = input.background_params.x;
    quad.background.colors[0].percentage = input.background_params.y;
    quad.background.colors[1].percentage = input.background_params.z;
    quad.corner_smoothing = input.corner_smoothing;
    var mask_alpha = 1.0;
    if ((input.quad_id & ROUNDED_MASK_FLAG) != 0u) {
        let mask = load_quad(input.quad_id & PRIMITIVE_ID_MASK).content_mask;
        mask_alpha = content_mask_alpha(input.position.xy, mask);
    }
    let prepared = PreparedBackground(input.background_color0, input.background_color1,
        input.background_tag);
    let background = background_color(prepared, quad.background, quad.bounds, input.position.xy);
    let unrounded = !has_rounded_corners(quad.corner_radii);

    if (quad.corner_smoothing > 0.0 && !unrounded) {
        return smooth_quad_color(quad, input.position.xy, background, input.border_color,
                                 mask_alpha);
    }

    let size = quad.bounds.size;
    let half_size = size / 2.0;
    let point = input.position.xy - quad.bounds.origin;
    let center_to_point = point - half_size;

    // Signed distance field threshold for inclusion of pixels. 0.5 is the
    // minimum distance between the center of the pixel and the edge.
    let antialias_threshold = 0.5;

    // Radius of the nearest corner
    let corner_radius = pick_corner_radius(center_to_point, quad.corner_radii);

    // Width of the nearest borders
    let border = vec2<f32>(
        select(
            quad.border_widths.right,
            quad.border_widths.left,
            center_to_point.x < 0.0),
        select(
            quad.border_widths.bottom,
            quad.border_widths.top,
            center_to_point.y < 0.0));

    // 0-width borders are reduced so that `inner_sdf >= antialias_threshold`.
    // The purpose of this is to not draw antialiasing pixels in this case.
    let reduced_border =
        vec2<f32>(select(border.x, -antialias_threshold, border.x == 0.0),
                  select(border.y, -antialias_threshold, border.y == 0.0));

    // Vector from the corner of the quad bounds to the point, after mirroring
    // the point into the bottom right quadrant. Both components are <= 0.
    let corner_to_point = abs(center_to_point) - half_size;

    // Vector from the point to the center of the rounded corner's circle, also
    // mirrored into bottom right quadrant.
    let corner_center_to_point = corner_to_point + corner_radius;

    // Whether the nearest point on the border is rounded
    let is_near_rounded_corner =
            corner_center_to_point.x >= 0 &&
            corner_center_to_point.y >= 0;

    // Vector from straight border inner corner to point.
    let straight_border_inner_corner_to_point = corner_to_point + reduced_border;

    // Whether the point is beyond the inner edge of the straight border.
    let is_beyond_inner_straight_border =
            straight_border_inner_corner_to_point.x > 0 ||
            straight_border_inner_corner_to_point.y > 0;

    // Whether the point is far enough inside the quad, such that the pixels are
    // not affected by the straight border.
    let is_within_inner_straight_border =
        straight_border_inner_corner_to_point.x < -antialias_threshold &&
        straight_border_inner_corner_to_point.y < -antialias_threshold;

    // Fast path for points that must be part of the background.
    //
    // This could be optimized further for large rounded corners by including
    // points in an inscribed rectangle, or some other quick linear check.
    // However, that might negatively impact performance in the case of
    // reasonable sizes for rounded corners.
    if (is_within_inner_straight_border && !is_near_rounded_corner) {
        return blend_color(background, mask_alpha);
    }

    // Signed distance of the point to the outside edge of the quad's border. It
    // is positive outside this edge, and negative inside.
    let outer_sdf = quad_sdf_impl(corner_center_to_point, corner_radius);

    // Approximate signed distance of the point to the inside edge of the quad's
    // border. It is negative outside this edge (within the border), and
    // positive inside.
    //
    // This is not always an accurate signed distance:
    // * The rounded portions with varying border width use an approximation of
    //   nearest-point-on-ellipse.
    // * When it is quickly known to be outside the edge, -1.0 is used.
    var inner_sdf = 0.0;
    if (corner_center_to_point.x <= 0 || corner_center_to_point.y <= 0) {
        // Fast paths for straight borders.
        inner_sdf = -max(straight_border_inner_corner_to_point.x,
                         straight_border_inner_corner_to_point.y);
    } else if (is_beyond_inner_straight_border) {
        // Fast path for points that must be outside the inner edge.
        inner_sdf = -1.0;
    } else if (reduced_border.x == reduced_border.y) {
        // Fast path for circular inner edge.
        inner_sdf = -(outer_sdf + reduced_border.x);
    } else {
        let ellipse_radii = max(vec2<f32>(0.0), corner_radius - reduced_border);
        inner_sdf = quarter_ellipse_sdf(corner_center_to_point, ellipse_radii);
    }

    // Negative when inside the border
    let border_sdf = max(inner_sdf, outer_sdf);

    var color = background;
    if (border_sdf < antialias_threshold) {
        var border_color = input.border_color;

        // Dashed border logic when border_style == 1
        if (quad.border_style == 1) {
            // Position along the perimeter in "dash space", where each dash
            // period has length 1
            var t = 0.0;

            // Total number of dash periods, so that the dash spacing can be
            // adjusted to evenly divide it
            var max_t = 0.0;

            // Border width is proportional to dash size. This is the behavior
            // used by browsers, but also avoids dashes from different segments
            // overlapping when dash size is smaller than the border width.
            //
            // Dash pattern: (2 * border width) dash, (1 * border width) gap
            let dash_length_per_width = 2.0;
            let dash_gap_per_width = 1.0;
            let dash_period_per_width = dash_length_per_width + dash_gap_per_width;

            // Since the dash size is determined by border width, the density of
            // dashes varies. Multiplying a pixel distance by this returns a
            // position in dash space - it has units (dash period / pixels). So
            // a dash velocity of (1 / 10) is 1 dash every 10 pixels.
            var dash_velocity = 0.0;

            // Dividing this by the border width gives the dash velocity
            let dv_numerator = 1.0 / dash_period_per_width;

            if (unrounded) {
                // When corners aren't rounded, the dashes are separately laid
                // out on each straight line, rather than around the whole
                // perimeter. This way each line starts and ends with a dash.
                let is_horizontal =
                        corner_center_to_point.x <
                        corner_center_to_point.y;

                // When applying dashed borders to just some, not all, the sides.
                // The way we chose border widths above sometimes comes with a 0 width value.
                // So we choose again to avoid division by zero.
                // TODO: A better solution exists taking a look at the whole file.
                // this does not fix single dashed borders at the corners
                let dashed_border = vec2<f32>(
                        max(
                            quad.border_widths.bottom,
                            quad.border_widths.top,
                        ),
                        max(
                            quad.border_widths.right,
                            quad.border_widths.left,
                        )
                   );

                let border_width = select(dashed_border.y, dashed_border.x, is_horizontal);
                dash_velocity = dv_numerator / border_width;
                t = select(point.y, point.x, is_horizontal) * dash_velocity;
                max_t = select(size.y, size.x, is_horizontal) * dash_velocity;
            } else {
                // When corners are rounded, the dashes are laid out clockwise
                // around the whole perimeter.

                let r_tr = quad.corner_radii.top_right;
                let r_br = quad.corner_radii.bottom_right;
                let r_bl = quad.corner_radii.bottom_left;
                let r_tl = quad.corner_radii.top_left;

                let w_t = quad.border_widths.top;
                let w_r = quad.border_widths.right;
                let w_b = quad.border_widths.bottom;
                let w_l = quad.border_widths.left;

                // Straight side dash velocities
                let dv_t = select(dv_numerator / w_t, 0.0, w_t <= 0.0);
                let dv_r = select(dv_numerator / w_r, 0.0, w_r <= 0.0);
                let dv_b = select(dv_numerator / w_b, 0.0, w_b <= 0.0);
                let dv_l = select(dv_numerator / w_l, 0.0, w_l <= 0.0);

                // Straight side lengths in dash space
                let s_t = (size.x - r_tl - r_tr) * dv_t;
                let s_r = (size.y - r_tr - r_br) * dv_r;
                let s_b = (size.x - r_br - r_bl) * dv_b;
                let s_l = (size.y - r_bl - r_tl) * dv_l;

                let corner_dash_velocity_tr = corner_dash_velocity(dv_t, dv_r);
                let corner_dash_velocity_br = corner_dash_velocity(dv_b, dv_r);
                let corner_dash_velocity_bl = corner_dash_velocity(dv_b, dv_l);
                let corner_dash_velocity_tl = corner_dash_velocity(dv_t, dv_l);

                // Corner lengths in dash space
                let c_tr = r_tr * (M_PI_F / 2.0) * corner_dash_velocity_tr;
                let c_br = r_br * (M_PI_F / 2.0) * corner_dash_velocity_br;
                let c_bl = r_bl * (M_PI_F / 2.0) * corner_dash_velocity_bl;
                let c_tl = r_tl * (M_PI_F / 2.0) * corner_dash_velocity_tl;

                // Cumulative dash space upto each segment
                let upto_tr = s_t;
                let upto_r = upto_tr + c_tr;
                let upto_br = upto_r + s_r;
                let upto_b = upto_br + c_br;
                let upto_bl = upto_b + s_b;
                let upto_l = upto_bl + c_bl;
                let upto_tl = upto_l + s_l;
                max_t = upto_tl + c_tl;

                if (is_near_rounded_corner) {
                    let radians = atan2(corner_center_to_point.y,
                                        corner_center_to_point.x);
                    let corner_t = radians * corner_radius;

                    if (center_to_point.x >= 0.0) {
                        if (center_to_point.y < 0.0) {
                            dash_velocity = corner_dash_velocity_tr;
                            // Subtracted because radians is pi/2 to 0 when
                            // going clockwise around the top right corner,
                            // since the y axis has been flipped
                            t = upto_r - corner_t * dash_velocity;
                        } else {
                            dash_velocity = corner_dash_velocity_br;
                            // Added because radians is 0 to pi/2 when going
                            // clockwise around the bottom-right corner
                            t = upto_br + corner_t * dash_velocity;
                        }
                    } else {
                        if (center_to_point.y >= 0.0) {
                            dash_velocity = corner_dash_velocity_bl;
                            // Subtracted because radians is pi/2 to 0 when
                            // going clockwise around the bottom-left corner,
                            // since the x axis has been flipped
                            t = upto_l - corner_t * dash_velocity;
                        } else {
                            dash_velocity = corner_dash_velocity_tl;
                            // Added because radians is 0 to pi/2 when going
                            // clockwise around the top-left corner, since both
                            // axis were flipped
                            t = upto_tl + corner_t * dash_velocity;
                        }
                    }
                } else {
                    // Straight borders
                    let is_horizontal =
                            corner_center_to_point.x <
                            corner_center_to_point.y;
                    if (is_horizontal) {
                        if (center_to_point.y < 0.0) {
                            dash_velocity = dv_t;
                            t = (point.x - r_tl) * dash_velocity;
                        } else {
                            dash_velocity = dv_b;
                            t = upto_bl - (point.x - r_bl) * dash_velocity;
                        }
                    } else {
                        if (center_to_point.x < 0.0) {
                            dash_velocity = dv_l;
                            t = upto_tl - (point.y - r_tl) * dash_velocity;
                        } else {
                            dash_velocity = dv_r;
                            t = upto_r + (point.y - r_tr) * dash_velocity;
                        }
                    }
                }
            }

            let dash_length = dash_length_per_width / dash_period_per_width;
            let desired_dash_gap = dash_gap_per_width / dash_period_per_width;

            // Straight borders should start and end with a dash, so max_t is
            // reduced to cause this.
            max_t -= select(0.0, dash_length, unrounded);
            if (max_t >= 1.0) {
                // Adjust dash gap to evenly divide max_t.
                let dash_count = floor(max_t);
                let dash_period = max_t / dash_count;
                border_color.a *= dash_alpha(
                    t,
                    dash_period,
                    dash_length,
                    dash_velocity,
                    antialias_threshold);
            } else if (unrounded) {
                // When there isn't enough space for the full gap between the
                // two start / end dashes of a straight border, reduce gap to
                // make them fit.
                let dash_gap = max_t - dash_length;
                if (dash_gap > 0.0) {
                    let dash_period = dash_length + dash_gap;
                    border_color.a *= dash_alpha(
                        t,
                        dash_period,
                        dash_length,
                        dash_velocity,
                        antialias_threshold);
                }
            }
        }

        border_color.a *= saturate(antialias_threshold - inner_sdf);
        color = over(background, border_color);
    }

    return blend_color(color, saturate(antialias_threshold - outer_sdf) * mask_alpha);
}

// Returns the dash velocity of a corner given the dash velocity of the two
// sides, by returning the slower velocity (larger dashes).
//
// Since 0 is used for dash velocity when the border width is 0 (instead of
// +inf), this returns the other dash velocity in that case.
//
// An alternative to this might be to appropriately interpolate the dash
// velocity around the corner, but that seems overcomplicated.
fn corner_dash_velocity(dv1: f32, dv2: f32) -> f32 {
    if (dv1 == 0.0) {
        return dv2;
    } else if (dv2 == 0.0) {
        return dv1;
    } else {
        return min(dv1, dv2);
    }
}

// Returns alpha used to render antialiased dashes.
// `t` is within the dash when `fmod(t, period) < length`.
fn dash_alpha(t: f32, period: f32, length: f32, dash_velocity: f32, antialias_threshold: f32) -> f32 {
    let half_period = period / 2;
    let half_length = length / 2;
    // Value in [-half_period, half_period].
    // The dash is in [-half_length, half_length].
    let centered = fmod(t + half_period - half_length, period) - half_period;
    // Signed distance for the dash, negative values are inside the dash.
    let signed_distance = abs(centered) - half_length;
    // Antialiased alpha based on the signed distance.
    return saturate(antialias_threshold - signed_distance / dash_velocity);
}

// This approximates distance to the nearest point to a quarter ellipse in a way
// that is sufficient for anti-aliasing when the ellipse is not very eccentric.
// The components of `point` are expected to be positive.
//
// Negative on the outside and positive on the inside.
fn quarter_ellipse_sdf(point: vec2<f32>, radii: vec2<f32>) -> f32 {
    // Scale the space to treat the ellipse like a unit circle.
    let circle_vec = point / radii;
    let unit_circle_sdf = length(circle_vec) - 1.0;
    // Approximate up-scaling of the length by using the average of the radii.
    //
    // TODO: A better solution would be to use the gradient of the implicit
    // function for an ellipse to approximate a scaling factor.
    return unit_circle_sdf * (radii.x + radii.y) * -0.5;
}

// Modulus that has the same sign as `a`.
fn fmod(a: f32, b: f32) -> f32 {
    return a - b * trunc(a / b);
}

// --- corner smoothing --- //
// Derived from figma-squircle by Tien Pham (MIT), see THIRD_PARTY_NOTICES.md.

const SMOOTH_EPSILON: f32 = 0.000001;
const SMOOTH_SEGMENT_STRAIGHT: u32 = 0u;
const SMOOTH_SEGMENT_FIRST_CUBIC: u32 = 1u;
const SMOOTH_SEGMENT_ARC: u32 = 2u;
const SMOOTH_SEGMENT_SECOND_CUBIC: u32 = 3u;
const SMOOTH_NO_CORNER: u32 = 4u;

struct SmoothCorners {
    horizontal_reaches: vec4<f32>,
    vertical_reaches: vec4<f32>,
    factors: vec4<f32>,
}

struct SmoothAxis {
    a: f32,
    b: f32,
    p: f32,
}

struct SmoothCornerParams {
    radius: f32,
    smoothing: f32,
    arc_sweep: f32,
    c: f32,
    d: f32,
    horizontal: SmoothAxis,
    vertical: SmoothAxis,
}

struct SmoothCubicPoint {
    point: vec2<f32>,
    tangent: vec2<f32>,
    distance: f32,
    path_t: f32,
}

struct SmoothSample {
    distance: f32,
    normal: vec2<f32>,
    path_t: f32,
    segment: u32,
    corner: u32,
}

fn smooth_split_side(side_length: f32, first_radius: f32, second_radius: f32) -> vec2<f32> {
    let total_radius = first_radius + second_radius;
    if (total_radius == 0.0) {
        return vec2<f32>(0.0);
    }
    let first_budget = side_length * first_radius / total_radius;
    return vec2<f32>(first_budget, side_length - first_budget);
}

fn smooth_factors(corner_smoothing: f32) -> vec4<f32> {
    let smoothing = clamp(corner_smoothing, 0.0, 1.0);
    let arc_sweep = 0.5 * M_PI_F * (1.0 - smoothing);
    let beta = (M_PI_F / 4.0) * smoothing;
    let join_handle_factor = tan(0.5 * beta);
    return vec4<f32>(
        smoothing,
        sin(0.5 * arc_sweep) * sqrt(2.0),
        join_handle_factor * cos(beta),
        join_handle_factor * sin(beta),
    );
}

fn smooth_prepare(size: vec2<f32>, radii_values: vec4<f32>, corner_smoothing: f32) -> SmoothCorners {
    var radii = array<f32, 4>(
        max(radii_values.x, 0.0),
        max(radii_values.y, 0.0),
        max(radii_values.z, 0.0),
        max(radii_values.w, 0.0),
    );
    var budgets = array<f32, 4>(-1.0, -1.0, -1.0, -1.0);
    var order = array<u32, 4>(0u, 1u, 3u, 2u);
    var horizontal_neighbors = array<u32, 4>(1u, 0u, 3u, 2u);
    var vertical_neighbors = array<u32, 4>(3u, 2u, 1u, 0u);

    for (var sweep = 0u; sweep < 3u; sweep += 1u) {
        for (var index = 0u; index < 3u - sweep; index += 1u) {
            if (radii[order[index]] < radii[order[index + 1u]]) {
                let swap = order[index];
                order[index] = order[index + 1u];
                order[index + 1u] = swap;
            }
        }
    }

    for (var rank = 0u; rank < 4u; rank += 1u) {
        let corner = order[rank];
        let radius = radii[corner];
        let horizontal_neighbor = horizontal_neighbors[corner];
        let vertical_neighbor = vertical_neighbors[corner];

        let horizontal_radius = radii[horizontal_neighbor];
        var horizontal_budget = 0.0;
        if (radius != 0.0 || horizontal_radius != 0.0) {
            if (budgets[horizontal_neighbor] >= 0.0) {
                horizontal_budget = size.x - budgets[horizontal_neighbor];
            } else {
                horizontal_budget = size.x * radius / (radius + horizontal_radius);
            }
        }

        let vertical_radius = radii[vertical_neighbor];
        var vertical_budget = 0.0;
        if (radius != 0.0 || vertical_radius != 0.0) {
            if (budgets[vertical_neighbor] >= 0.0) {
                vertical_budget = size.y - budgets[vertical_neighbor];
            } else {
                vertical_budget = size.y * radius / (radius + vertical_radius);
            }
        }

        let budget = max(0.0, min(horizontal_budget, vertical_budget));
        budgets[corner] = budget;
        radii[corner] = min(radius, budget);
    }

    let top = smooth_split_side(size.x, radii[0], radii[1]);
    let bottom = smooth_split_side(size.x, radii[3], radii[2]);
    let left = smooth_split_side(size.y, radii[0], radii[3]);
    let right = smooth_split_side(size.y, radii[1], radii[2]);
    let horizontal_budgets = max(vec4<f32>(top.x, top.y, bottom.y, bottom.x), vec4<f32>(0.0));
    let vertical_budgets = max(vec4<f32>(left.x, right.x, right.y, left.y), vec4<f32>(0.0));
    let clamped_radii = min(max(radii_values, vec4<f32>(0.0)),
                            min(horizontal_budgets, vertical_budgets));
    let reaches = clamped_radii * (1.0 + clamp(corner_smoothing, 0.0, 1.0));

    var prepared: SmoothCorners;
    prepared.horizontal_reaches = min(reaches, horizontal_budgets);
    prepared.vertical_reaches = min(reaches, vertical_budgets);
    prepared.factors = smooth_factors(corner_smoothing);
    return prepared;
}

fn smooth_corner_params(corner_radius: f32, horizontal_reach: f32, vertical_reach: f32,
                        factors: vec4<f32>) -> SmoothCornerParams {
    let safe_horizontal_reach = max(horizontal_reach, 0.0);
    let safe_vertical_reach = max(vertical_reach, 0.0);
    let radius = min(max(corner_radius, 0.0), min(safe_horizontal_reach, safe_vertical_reach));
    let smoothing = select(0.0, factors.x, radius > SMOOTH_EPSILON);
    let desired_reach = radius * (1.0 + smoothing);
    let arc_delta = factors.y * radius;
    let c = factors.z * radius;
    let d = factors.w * radius;
    let core_length = arc_delta + c + d;
    let ideal_b = max((desired_reach - core_length) / 3.0, 0.0);
    let horizontal_available = max(safe_horizontal_reach - core_length, 0.0);
    let vertical_available = max(safe_vertical_reach - core_length, 0.0);
    let shared_b = min(ideal_b, min(horizontal_available * (5.0 / 6.0),
                                    vertical_available * (5.0 / 6.0)));

    var params: SmoothCornerParams;
    params.radius = radius;
    params.smoothing = smoothing;
    params.arc_sweep = 0.5 * M_PI_F * (1.0 - smoothing);
    params.c = c;
    params.d = d;
    params.horizontal = SmoothAxis(horizontal_available - shared_b, shared_b, safe_horizontal_reach);
    params.vertical = SmoothAxis(vertical_available - shared_b, shared_b, safe_vertical_reach);
    return params;
}

fn smooth_cubic_point(axis: SmoothAxis, c: f32, d: f32, t: f32) -> vec2<f32> {
    let x1 = 3.0 * axis.a;
    let x2 = 3.0 * (axis.b - axis.a);
    let x3 = axis.a - 2.0 * axis.b + c;
    return vec2<f32>(t * (x1 + t * (x2 + t * x3)), d * t * t * t);
}

fn smooth_cubic_derivative(axis: SmoothAxis, c: f32, d: f32, t: f32) -> vec2<f32> {
    let x1 = 3.0 * axis.a;
    let x2 = 3.0 * (axis.b - axis.a);
    let x3 = axis.a - 2.0 * axis.b + c;
    return vec2<f32>(x1 + 2.0 * x2 * t + 3.0 * x3 * t * t, 3.0 * d * t * t);
}

fn smooth_cubic_second_derivative(axis: SmoothAxis, c: f32, d: f32, t: f32) -> vec2<f32> {
    let x2 = 3.0 * (axis.b - axis.a);
    let x3 = axis.a - 2.0 * axis.b + c;
    return vec2<f32>(2.0 * x2 + 6.0 * x3 * t, 6.0 * d * t);
}

fn smooth_closest_cubic(point: vec2<f32>, axis: SmoothAxis, c: f32, d: f32) -> SmoothCubicPoint {
    let y_seed = pow(clamp(point.y / max(d, 0.00001), 0.0, 1.0), 1.0 / 3.0);
    let chord = smooth_cubic_point(axis, c, d, 1.0);
    let chord_seed = clamp(dot(point, chord) / max(dot(chord, chord), SMOOTH_EPSILON), 0.0, 1.0);
    let y_delta = smooth_cubic_point(axis, c, d, y_seed) - point;
    let chord_delta = smooth_cubic_point(axis, c, d, chord_seed) - point;
    var t = select(y_seed, chord_seed, dot(chord_delta, chord_delta) < dot(y_delta, y_delta));

    for (var iteration = 0u; iteration < 4u; iteration += 1u) {
        let curve_point = smooth_cubic_point(axis, c, d, t);
        let tangent = smooth_cubic_derivative(axis, c, d, t);
        let second_derivative = smooth_cubic_second_derivative(axis, c, d, t);
        let delta = curve_point - point;
        let denominator = dot(tangent, tangent) + dot(delta, second_derivative);
        if (abs(denominator) > SMOOTH_EPSILON) {
            t = clamp(t - dot(delta, tangent) / denominator, 0.0, 1.0);
        }
    }

    var closest: SmoothCubicPoint;
    closest.path_t = t;
    closest.point = smooth_cubic_point(axis, c, d, t);
    closest.distance = length(point - closest.point);

    let start_distance = length(point);
    if (start_distance < closest.distance) {
        closest.path_t = 0.0;
        closest.point = vec2<f32>(0.0);
        closest.distance = start_distance;
    }

    let end_distance = length(point - chord);
    if (end_distance < closest.distance) {
        closest.path_t = 1.0;
        closest.point = chord;
        closest.distance = end_distance;
    }

    closest.tangent = smooth_cubic_derivative(axis, c, d, closest.path_t);
    return closest;
}

fn smooth_signed_distance(delta: vec2<f32>, normal: vec2<f32>, distance: f32) -> f32 {
    return select(-distance, distance, dot(delta, normal) >= 0.0);
}

fn smooth_unfold_normal(normal: vec2<f32>, mirrored: bool) -> vec2<f32> {
    return select(vec2<f32>(normal.x, -normal.y), vec2<f32>(-normal.y, normal.x), mirrored);
}

fn smooth_corner_sample(corner_to_point: vec2<f32>, params: SmoothCornerParams) -> SmoothSample {
    var sample: SmoothSample;
    sample.corner = SMOOTH_NO_CORNER;
    let z = corner_to_point + vec2<f32>(params.horizontal.p, params.vertical.p);

    if (params.radius <= SMOOTH_EPSILON || z.x <= 0.0 || z.y <= 0.0) {
        sample.distance = max(corner_to_point.x, corner_to_point.y);
        sample.normal = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0),
                               corner_to_point.x > corner_to_point.y);
        sample.path_t = 0.0;
        sample.segment = SMOOTH_SEGMENT_STRAIGHT;
        return sample;
    }

    let horizontal_point = vec2<f32>(z.x, params.vertical.p - z.y);
    let vertical_point = vec2<f32>(z.y, params.horizontal.p - z.x);
    let circle_center = vec2<f32>(params.horizontal.p - params.radius, params.radius);
    let join = vec2<f32>(params.horizontal.a + params.horizontal.b + params.c, params.d);
    let start_direction = (join - circle_center) / params.radius;
    let to_point = horizontal_point - circle_center;
    let to_point_length = length(to_point);
    let point_direction = select(start_direction, to_point / max(to_point_length, SMOOTH_EPSILON),
                                 to_point_length > SMOOTH_EPSILON);

    let cross_z = start_direction.x * point_direction.y - start_direction.y * point_direction.x;
    let arc_angle = clamp(atan2(cross_z, dot(start_direction, point_direction)), 0.0,
                          params.arc_sweep);
    let arc_sine = sin(arc_angle);
    let arc_cosine = cos(arc_angle);
    let arc_normal = vec2<f32>(
        arc_cosine * start_direction.x - arc_sine * start_direction.y,
        arc_sine * start_direction.x + arc_cosine * start_direction.y,
    );
    let arc_delta = horizontal_point - (circle_center + params.radius * arc_normal);

    sample.distance = smooth_signed_distance(arc_delta, arc_normal, length(arc_delta));
    sample.normal = smooth_unfold_normal(arc_normal, false);
    sample.path_t = select(0.0, arc_angle / max(params.arc_sweep, SMOOTH_EPSILON),
                           params.arc_sweep > SMOOTH_EPSILON);
    sample.segment = SMOOTH_SEGMENT_ARC;

    if (params.smoothing > SMOOTH_EPSILON) {
        let horizontal_bounds_delta = max(vec2<f32>(0.0),
                                          max(-horizontal_point, horizontal_point - join));
        if (dot(horizontal_bounds_delta, horizontal_bounds_delta) <=
                sample.distance * sample.distance * 1.000001 + SMOOTH_EPSILON) {
            let cubic = smooth_closest_cubic(horizontal_point, params.horizontal, params.c,
                                             params.d);
            let normal = normalize(vec2<f32>(cubic.tangent.y, -cubic.tangent.x));
            let distance = smooth_signed_distance(horizontal_point - cubic.point, normal,
                                                  cubic.distance);
            if (abs(distance) <= abs(sample.distance)) {
                sample.distance = distance;
                sample.normal = smooth_unfold_normal(normal, false);
                sample.path_t = cubic.path_t;
                sample.segment = SMOOTH_SEGMENT_FIRST_CUBIC;
            }
        }

        let vertical_join = vec2<f32>(params.vertical.a + params.vertical.b + params.c, params.d);
        let vertical_bounds_delta = max(vec2<f32>(0.0),
                                        max(-vertical_point, vertical_point - vertical_join));
        if (dot(vertical_bounds_delta, vertical_bounds_delta) <=
                sample.distance * sample.distance * 1.000001 + SMOOTH_EPSILON) {
            let cubic = smooth_closest_cubic(vertical_point, params.vertical, params.c, params.d);
            let normal = normalize(vec2<f32>(cubic.tangent.y, -cubic.tangent.x));
            let distance = smooth_signed_distance(vertical_point - cubic.point, normal,
                                                  cubic.distance);
            if (abs(distance) <= abs(sample.distance)) {
                sample.distance = distance;
                sample.normal = smooth_unfold_normal(normal, true);
                sample.path_t = cubic.path_t;
                sample.segment = SMOOTH_SEGMENT_SECOND_CUBIC;
            }
        }
    }

    return sample;
}

fn smooth_cubic_length(params: SmoothCornerParams, axis: SmoothAxis, end_t: f32) -> f32 {
    let half_t = clamp(end_t, 0.0, 1.0) / 2.0;
    if (half_t <= 0.0 || params.smoothing <= 0.0) {
        return 0.0;
    }
    let offset1 = half_t * 0.5384693101;
    let offset2 = half_t * 0.9061798459;
    let speed0 = length(smooth_cubic_derivative(axis, params.c, params.d, half_t));
    let speed1 = length(smooth_cubic_derivative(axis, params.c, params.d, half_t - offset1)) +
        length(smooth_cubic_derivative(axis, params.c, params.d, half_t + offset1));
    let speed2 = length(smooth_cubic_derivative(axis, params.c, params.d, half_t - offset2)) +
        length(smooth_cubic_derivative(axis, params.c, params.d, half_t + offset2));
    return half_t * (0.5688888889 * speed0 + 0.4786286705 * speed1 + 0.2369268851 * speed2);
}

fn smooth_corner_length(params: SmoothCornerParams) -> f32 {
    return smooth_cubic_length(params, params.horizontal, 1.0) +
        params.radius * params.arc_sweep +
        smooth_cubic_length(params, params.vertical, 1.0);
}

fn smooth_corner_progress(params: SmoothCornerParams, sample: SmoothSample,
                          total_length: f32) -> f32 {
    if (sample.segment == SMOOTH_SEGMENT_FIRST_CUBIC) {
        return smooth_cubic_length(params, params.horizontal, sample.path_t);
    }
    if (sample.segment == SMOOTH_SEGMENT_ARC) {
        return smooth_cubic_length(params, params.horizontal, 1.0) +
            params.radius * params.arc_sweep * sample.path_t;
    }
    if (sample.segment == SMOOTH_SEGMENT_SECOND_CUBIC) {
        return total_length - smooth_cubic_length(params, params.vertical, sample.path_t);
    }
    return 0.0;
}

fn smooth_is_corner_candidate(point: vec2<f32>, size: vec2<f32>, horizontal_extent: f32,
                              vertical_extent: f32, corner: u32) -> bool {
    if (horizontal_extent <= SMOOTH_EPSILON || vertical_extent <= SMOOTH_EPSILON) {
        return false;
    }
    if (corner == 0u) {
        return point.x <= horizontal_extent && point.y <= vertical_extent;
    }
    if (corner == 1u) {
        return size.x - point.x <= horizontal_extent && point.y <= vertical_extent;
    }
    if (corner == 2u) {
        return size.x - point.x <= horizontal_extent && size.y - point.y <= vertical_extent;
    }
    return point.x <= horizontal_extent && size.y - point.y <= vertical_extent;
}

fn smooth_has_corner_candidate(point: vec2<f32>, size: vec2<f32>, prepared: SmoothCorners) -> bool {
    for (var corner = 0u; corner < 4u; corner += 1u) {
        if (smooth_is_corner_candidate(point, size, prepared.horizontal_reaches[corner],
                                       prepared.vertical_reaches[corner], corner)) {
            return true;
        }
    }
    return false;
}

fn smooth_corner_to_point(point: vec2<f32>, size: vec2<f32>, corner: u32) -> vec2<f32> {
    if (corner == 0u) {
        return -point;
    }
    if (corner == 1u) {
        return vec2<f32>(point.x - size.x, -point.y);
    }
    if (corner == 2u) {
        return point - size;
    }
    return vec2<f32>(-point.x, point.y - size.y);
}

fn smooth_orient_normal(normal: vec2<f32>, corner: u32) -> vec2<f32> {
    if (corner == 0u) {
        return -normal;
    }
    if (corner == 1u) {
        return vec2<f32>(normal.x, -normal.y);
    }
    if (corner == 2u) {
        return normal;
    }
    return vec2<f32>(-normal.x, normal.y);
}

fn smooth_straight_sample(point: vec2<f32>, size: vec2<f32>, prepared: SmoothCorners) -> SmoothSample {
    let h = prepared.horizontal_reaches;
    let v = prepared.vertical_reaches;

    var nearest_delta = point - vec2<f32>(clamp(point.x, h.x, max(h.x, size.x - h.y)), 0.0);
    var nearest_normal = vec2<f32>(0.0, -1.0);
    var nearest_distance_squared = dot(nearest_delta, nearest_delta);

    var candidate_delta = point - vec2<f32>(size.x, clamp(point.y, v.y, max(v.y, size.y - v.z)));
    var candidate_distance_squared = dot(candidate_delta, candidate_delta);
    if (candidate_distance_squared < nearest_distance_squared) {
        nearest_delta = candidate_delta;
        nearest_normal = vec2<f32>(1.0, 0.0);
        nearest_distance_squared = candidate_distance_squared;
    }

    candidate_delta = point - vec2<f32>(clamp(point.x, h.w, max(h.w, size.x - h.z)), size.y);
    candidate_distance_squared = dot(candidate_delta, candidate_delta);
    if (candidate_distance_squared < nearest_distance_squared) {
        nearest_delta = candidate_delta;
        nearest_normal = vec2<f32>(0.0, 1.0);
        nearest_distance_squared = candidate_distance_squared;
    }

    candidate_delta = point - vec2<f32>(0.0, clamp(point.y, v.x, max(v.x, size.y - v.w)));
    candidate_distance_squared = dot(candidate_delta, candidate_delta);
    if (candidate_distance_squared < nearest_distance_squared) {
        nearest_delta = candidate_delta;
        nearest_normal = vec2<f32>(-1.0, 0.0);
        nearest_distance_squared = candidate_distance_squared;
    }

    var sample: SmoothSample;
    sample.distance = smooth_signed_distance(nearest_delta, nearest_normal,
                                             sqrt(nearest_distance_squared));
    sample.normal = nearest_normal;
    sample.path_t = 0.0;
    sample.segment = SMOOTH_SEGMENT_STRAIGHT;
    sample.corner = SMOOTH_NO_CORNER;
    return sample;
}

// `point` is relative to the rectangle's origin.
fn smooth_rect_sample(point: vec2<f32>, size: vec2<f32>, radii: vec4<f32>,
                      prepared: SmoothCorners) -> SmoothSample {
    var result = smooth_straight_sample(point, size, prepared);
    if (!smooth_has_corner_candidate(point, size, prepared)) {
        return result;
    }

    for (var corner = 0u; corner < 4u; corner += 1u) {
        if (smooth_is_corner_candidate(point, size, prepared.horizontal_reaches[corner],
                                       prepared.vertical_reaches[corner], corner)) {
            let params = smooth_corner_params(radii[corner], prepared.horizontal_reaches[corner],
                                              prepared.vertical_reaches[corner], prepared.factors);
            if (params.radius > SMOOTH_EPSILON) {
                var candidate = smooth_corner_sample(smooth_corner_to_point(point, size, corner),
                                                     params);
                candidate.normal = smooth_orient_normal(candidate.normal, corner);
                candidate.corner = corner;
                if (abs(candidate.distance) <= abs(result.distance)) {
                    result = candidate;
                }
            }
        }
    }

    return result;
}

fn smooth_rect_sdf(point: vec2<f32>, bounds: Bounds, corner_radii: Corners,
                   corner_smoothing: f32) -> f32 {
    let radii = corners_to_vec4(corner_radii);
    let prepared = smooth_prepare(bounds.size, radii, corner_smoothing);
    return smooth_rect_sample(point - bounds.origin, bounds.size, radii, prepared).distance;
}

fn smooth_dash_alpha(quad: Quad, sample: SmoothSample, prepared: SmoothCorners,
                     point: vec2<f32>, center_to_point: vec2<f32>, border: vec2<f32>,
                     straight_border_inner_corner_to_point: vec2<f32>) -> f32 {
    let antialias_threshold = 0.5;
    let dash_length_per_width = 2.0;
    let dash_gap_per_width = 1.0;
    let dash_period_per_width = dash_length_per_width + dash_gap_per_width;
    let dv_numerator = 1.0 / dash_period_per_width;
    let size = quad.bounds.size;
    let h = prepared.horizontal_reaches;
    let v = prepared.vertical_reaches;

    let w_t = quad.border_widths.top;
    let w_r = quad.border_widths.right;
    let w_b = quad.border_widths.bottom;
    let w_l = quad.border_widths.left;
    let dv_t = select(dv_numerator / w_t, 0.0, w_t <= 0.0);
    let dv_r = select(dv_numerator / w_r, 0.0, w_r <= 0.0);
    let dv_b = select(dv_numerator / w_b, 0.0, w_b <= 0.0);
    let dv_l = select(dv_numerator / w_l, 0.0, w_l <= 0.0);

    let s_t = (size.x - h.x - h.y) * dv_t;
    let s_r = (size.y - v.y - v.z) * dv_r;
    let s_b = (size.x - h.z - h.w) * dv_b;
    let s_l = (size.y - v.w - v.x) * dv_l;

    let corner_velocities = vec4<f32>(
        corner_dash_velocity(dv_t, dv_l),
        corner_dash_velocity(dv_t, dv_r),
        corner_dash_velocity(dv_b, dv_r),
        corner_dash_velocity(dv_b, dv_l),
    );
    let radii = corners_to_vec4(quad.corner_radii);
    let corner_lengths = vec4<f32>(
        smooth_corner_length(smooth_corner_params(radii.x, h.x, v.x, prepared.factors)),
        smooth_corner_length(smooth_corner_params(radii.y, h.y, v.y, prepared.factors)),
        smooth_corner_length(smooth_corner_params(radii.z, h.z, v.z, prepared.factors)),
        smooth_corner_length(smooth_corner_params(radii.w, h.w, v.w, prepared.factors)),
    );
    let c = corner_lengths * corner_velocities;

    let upto_tr = s_t;
    let upto_r = upto_tr + c.y;
    let upto_br = upto_r + s_r;
    let upto_b = upto_br + c.z;
    let upto_bl = upto_b + s_b;
    let upto_l = upto_bl + c.w;
    let upto_tl = upto_l + s_l;
    let max_t = upto_tl + c.x;

    var t = 0.0;
    var dash_velocity = 0.0;
    if (sample.corner != SMOOTH_NO_CORNER && sample.segment != SMOOTH_SEGMENT_STRAIGHT) {
        let corner = sample.corner;
        let corner_length = corner_lengths[corner];
        let params = smooth_corner_params(radii[corner], h[corner], v[corner], prepared.factors);
        let progress = smooth_corner_progress(params, sample, corner_length);
        dash_velocity = corner_velocities[corner];
        if (corner == 0u) {
            t = upto_tl + (corner_length - progress) * dash_velocity;
        } else if (corner == 1u) {
            t = upto_tr + progress * dash_velocity;
        } else if (corner == 2u) {
            t = upto_br + (corner_length - progress) * dash_velocity;
        } else {
            t = upto_bl + progress * dash_velocity;
        }
    } else {
        var is_horizontal =
            straight_border_inner_corner_to_point.x < straight_border_inner_corner_to_point.y;
        if (select(border.x, border.y, is_horizontal) <= 0.0) {
            is_horizontal = !is_horizontal;
        }
        if (is_horizontal) {
            if (center_to_point.y < 0.0) {
                dash_velocity = dv_t;
                t = (point.x - h.x) * dash_velocity;
            } else {
                dash_velocity = dv_b;
                t = upto_bl - (point.x - h.w) * dash_velocity;
            }
        } else {
            if (center_to_point.x < 0.0) {
                dash_velocity = dv_l;
                t = upto_tl - (point.y - v.x) * dash_velocity;
            } else {
                dash_velocity = dv_r;
                t = upto_r + (point.y - v.y) * dash_velocity;
            }
        }
    }

    if (max_t < 1.0) {
        return 1.0;
    }
    let dash_count = floor(max_t);
    let dash_period = max_t / dash_count;
    let dash_length = dash_length_per_width / dash_period_per_width;
    return dash_alpha(t, dash_period, dash_length, dash_velocity, antialias_threshold);
}

fn smooth_quad_color(quad: Quad, position: vec2<f32>, background_color: vec4<f32>,
                     input_border_color: vec4<f32>, mask_alpha: f32) -> vec4<f32> {
    let antialias_threshold = 0.5;
    let radii = corners_to_vec4(quad.corner_radii);
    let size = quad.bounds.size;
    let point = position - quad.bounds.origin;
    let prepared = smooth_prepare(size, radii, quad.corner_smoothing);
    let sample = smooth_rect_sample(point, size, radii, prepared);
    let outer_sdf = sample.distance;

    if (quad.border_widths.top == 0.0 && quad.border_widths.right == 0.0 &&
            quad.border_widths.bottom == 0.0 && quad.border_widths.left == 0.0) {
        return blend_color(background_color, saturate(antialias_threshold - outer_sdf) * mask_alpha);
    }

    let half_size = size / 2.0;
    let center_to_point = point - half_size;
    var border = vec2<f32>(
        select(quad.border_widths.right, quad.border_widths.left, center_to_point.x < 0.0),
        select(quad.border_widths.bottom, quad.border_widths.top, center_to_point.y < 0.0));
    if (sample.corner == 0u) {
        border = vec2<f32>(quad.border_widths.left, quad.border_widths.top);
    } else if (sample.corner == 1u) {
        border = vec2<f32>(quad.border_widths.right, quad.border_widths.top);
    } else if (sample.corner == 2u) {
        border = vec2<f32>(quad.border_widths.right, quad.border_widths.bottom);
    } else if (sample.corner == 3u) {
        border = vec2<f32>(quad.border_widths.left, quad.border_widths.bottom);
    }

    let reduced_border = vec2<f32>(select(border.x, -antialias_threshold, border.x == 0.0),
                                   select(border.y, -antialias_threshold, border.y == 0.0));
    let straight_border_inner_corner_to_point = abs(center_to_point) - half_size + reduced_border;
    let near_curve = sample.segment != SMOOTH_SEGMENT_STRAIGHT;

    if (straight_border_inner_corner_to_point.x < -antialias_threshold &&
            straight_border_inner_corner_to_point.y < -antialias_threshold && !near_curve) {
        return blend_color(background_color, mask_alpha);
    }

    var inner_sdf = 0.0;
    if (near_curve) {
        let normal = abs(sample.normal);
        let active_sides = vec2<f32>(select(0.0, 1.0, border.x > 0.0),
                                     select(0.0, 1.0, border.y > 0.0));
        let effective_width = length(border * normal) -
            antialias_threshold * (1.0 - length(active_sides * normal));
        inner_sdf = -(outer_sdf + effective_width);
    } else {
        inner_sdf = -max(straight_border_inner_corner_to_point.x,
                         straight_border_inner_corner_to_point.y);
    }

    var color = background_color;
    if (max(inner_sdf, outer_sdf) < antialias_threshold) {
        var border_color = input_border_color;
        if (quad.border_style == 1u) {
            border_color.a *= smooth_dash_alpha(quad, sample, prepared, point, center_to_point,
                                                border, straight_border_inner_corner_to_point);
        }
        let blended_border = over(background_color, border_color);
        color = mix(background_color, blended_border, saturate(antialias_threshold - inner_sdf));
    }

    return blend_color(color, saturate(antialias_threshold - outer_sdf) * mask_alpha);
}

fn smooth_shadow_alpha(shadow: Shadow, position: vec2<f32>) -> f32 {
    var alpha = 0.0;
    if (shadow.blur_radius == 0.0) {
        alpha = saturate(0.5 - smooth_rect_sdf(position, shadow.shape_bounds,
                                               shadow.shape_corner_radii, shadow.corner_smoothing));
    } else {
        let blur_limit = 3.0 * shadow.blur_radius;
        let size = shadow.shape_bounds.size;
        let half_size = size / 2.0;
        let center_to_point = position - (shadow.shape_bounds.origin + half_size);
        let outside_delta = max(abs(center_to_point) - half_size, vec2<f32>(0.0));
        if (dot(outside_delta, outside_delta) <= blur_limit * blur_limit) {
            let radii = corners_to_vec4(shadow.shape_corner_radii);
            let prepared = smooth_prepare(size, radii, shadow.corner_smoothing);
            let point = position - shadow.shape_bounds.origin;
            let edge_depth = min(min(point.x, size.x - point.x), min(point.y, size.y - point.y));
            if (!smooth_has_corner_candidate(point, size, prepared) && edge_depth >= blur_limit) {
                alpha = 1.0;
            } else {
                let distance = smooth_rect_sample(point, size, radii, prepared).distance;
                let normalized = distance / (sqrt(2.0) * shadow.blur_radius);
                alpha = saturate(0.5 - 0.5 * erf7(normalized));
            }
        }
    }

    if (shadow.inset != 0u) {
        alpha = (1.0 - alpha) * saturate(0.5 - rounded_rect_sdf(position, shadow.bounds,
            shadow.corner_radii, shadow.corner_smoothing));
    }
    return alpha;
}

// --- opaque quads --- //

struct OpaqueQuadVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vs_opaque_quad(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> OpaqueQuadVarying {
    let quad_id = globals.quad_count - 1u - instance_id;
    let quad = load_quad(quad_id);

    var out = OpaqueQuadVarying();
    if (!is_opaque_rectangle(quad)) {
        out.position = CULLED_POSITION;
        return out;
    }

    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let clipped = clip_to_mask(unit_vertex, quad.bounds, quad.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    out.position.z = quad_depth(quad_id);
    out.color = blend_color(hsla_to_rgba(quad.background.solid), 1.0);
    return out;
}

@fragment
fn fs_opaque_quad(input: OpaqueQuadVarying) -> @location(0) vec4<f32> {
    return input.color;
}

// --- shadows --- //

struct Shadow {
    order: u32,
    blur_radius: f32,
    // The area the shadow paints: the blurred extent of a drop shadow, or the element
    // that an inset shadow is clipped to.
    bounds: Bounds,
    corner_radii: Corners,
    content_mask: ContentMask,
    color: Hsla,
    // The shape that is blurred: the silhouette of a drop shadow, or the hole of an
    // inset shadow.
    shape_bounds: Bounds,
    shape_corner_radii: Corners,
    // 0 = drop shadow, 1 = inset shadow.
    inset: u32,
    corner_smoothing: f32,
}

struct ShadowVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    @location(1) @interpolate(flat) shadow_id: u32,
    @location(2) @interpolate(flat) blur_shape: vec4<f32>,
    @location(3) @interpolate(flat) blur_r1: vec4<f32>,
    @location(4) @interpolate(flat) blur_exponent: vec4<f32>,
    @location(5) @interpolate(flat) blur_scale: vec4<f32>,
    // What the fragment stage needs of the instance, so that it doesn't read the
    // instance again for every pixel: where instances travel in a texture, that is a
    // dozen texel fetches a pixel, the costliest thing a frame does on a mobile GPU.
    @location(6) @interpolate(flat) bounds: vec4<f32>,
    @location(7) @interpolate(flat) corner_radii: vec4<f32>,
    @location(8) @interpolate(flat) shape_bounds: vec4<f32>,
    @location(9) @interpolate(flat) shape_corner_radii: vec4<f32>,
    // The blur radius, and whether the shadow is inset.
    @location(10) @interpolate(flat) blur_radius_and_inset: vec2<f32>,
    @location(11) @interpolate(flat) corner_smoothing: f32,
}

struct PreparedBlurredRoundedRect {
    shape: vec4<f32>,
    r1: vec4<f32>,
    exponent: vec4<f32>,
    scale: vec4<f32>,
}

fn erf7(input: f32) -> f32 {
    let x = clamp(input, -10.0, 10.0) * (2.0 / sqrt(M_PI_F));
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    return y / sqrt(1.0 + y * y);
}

// Raph Levien's blurred rounded rectangle approximation, whose blur s is sigma * sqrt(2):
// https://raphlinus.github.io/graphics/2020/04/21/blurred-rounded-rects.html
fn prepare_blurred_rounded_rect(size: vec2<f32>, corner_radii: Corners, sigma: f32) -> PreparedBlurredRoundedRect {
    let s = max(sigma * sqrt(2.0), 1e-6);
    let s_inv = 1.0 / s;
    let min_edge = min(size.x, size.y);
    let r_max = 0.5 * min_edge;
    let radii = vec4<f32>(corner_radii.top_left, corner_radii.top_right,
                          corner_radii.bottom_right, corner_radii.bottom_left);
    let r0 = min(sqrt(radii * radii + 1.15 * 1.15 * s * s), vec4<f32>(r_max));
    let r1 = min(sqrt(radii * radii + 4.0 * s * s), vec4<f32>(r_max));

    let half_extent = 0.5 * s_inv * size;
    let delta = 1.25 * s * (exp(-half_extent.x * half_extent.x) - exp(-half_extent.y * half_extent.y));
    let adjusted_size = vec2<f32>(size.x + min(delta, 0.0), size.y - max(delta, 0.0));
    let peak = s_inv * 0.5 * (max(adjusted_size.x, adjusted_size.y) - 0.5 * radii);

    var output: PreparedBlurredRoundedRect;
    output.shape = vec4<f32>(0.5 * adjusted_size, s_inv, min_edge);
    output.r1 = r1;
    output.exponent = 2.0 * r1 / r0;
    output.scale = 0.5 * vec4<f32>(erf7(peak.x), erf7(peak.y), erf7(peak.z), erf7(peak.w));
    return output;
}

fn pick_corner(center_to_point: vec2<f32>, values: vec4<f32>) -> f32 {
    return pick_corner_radius(center_to_point, Corners(values.x, values.y, values.z, values.w));
}

fn blurred_rounded_rect(center_to_point: vec2<f32>, prepared: PreparedBlurredRoundedRect) -> f32 {
    let r1 = pick_corner(center_to_point, prepared.r1);
    let exponent = pick_corner(center_to_point, prepared.exponent);
    let scale = pick_corner(center_to_point, prepared.scale);
    let s_inv = prepared.shape.z;
    let min_edge = prepared.shape.w;

    let p0 = abs(center_to_point) - (prepared.shape.xy - r1);
    let p1 = max(p0, vec2<f32>(0.0));
    var d_pos: f32;
    if (p1.x > 0.0 && p1.y > 0.0) {
        d_pos = pow(pow(p1.x, exponent) + pow(p1.y, exponent), 1.0 / exponent);
    } else {
        d_pos = p1.x + p1.y;
    }

    let d_neg = min(max(p0.x, p0.y), 0.0);
    let d = d_pos + d_neg - r1;
    return scale * (erf7(s_inv * (min_edge + d)) - erf7(s_inv * d));
}

@vertex
fn vs_shadow(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> ShadowVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    var shadow = load_shadow(instance_id);

    var out = ShadowVarying();
    let clipped = clip_to_mask(unit_vertex, shadow.bounds, shadow.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    out.color = hsla_to_rgba(shadow.color);
    out.shadow_id = instance_id
        | select(0u, ROUNDED_MASK_FLAG, has_rounded_corners(shadow.content_mask.corner_radii));
    let blur = prepare_blurred_rounded_rect(shadow.shape_bounds.size, shadow.shape_corner_radii,
                                            shadow.blur_radius);
    out.blur_shape = blur.shape;
    out.blur_r1 = blur.r1;
    out.blur_exponent = blur.exponent;
    out.blur_scale = blur.scale;
    out.bounds = vec4<f32>(shadow.bounds.origin, shadow.bounds.size);
    out.corner_radii = corners_to_vec4(shadow.corner_radii);
    out.shape_bounds = vec4<f32>(shadow.shape_bounds.origin, shadow.shape_bounds.size);
    out.shape_corner_radii = corners_to_vec4(shadow.shape_corner_radii);
    out.blur_radius_and_inset = vec2<f32>(shadow.blur_radius, f32(shadow.inset));
    out.corner_smoothing = shadow.corner_smoothing;
    return out;
}

@fragment
fn fs_shadow(input: ShadowVarying) -> @location(0) vec4<f32> {
    var shadow: Shadow;
    shadow.blur_radius = input.blur_radius_and_inset.x;
    shadow.inset = u32(input.blur_radius_and_inset.y);
    shadow.bounds = Bounds(input.bounds.xy, input.bounds.zw);
    shadow.corner_radii = vec4_to_corners(input.corner_radii);
    shadow.shape_bounds = Bounds(input.shape_bounds.xy, input.shape_bounds.zw);
    shadow.shape_corner_radii = vec4_to_corners(input.shape_corner_radii);
    shadow.corner_smoothing = input.corner_smoothing;
    var mask_alpha = 1.0;
    if ((input.shadow_id & ROUNDED_MASK_FLAG) != 0u) {
        let mask = load_shadow(input.shadow_id & PRIMITIVE_ID_MASK).content_mask;
        mask_alpha = content_mask_alpha(input.position.xy, mask);
    }
    if (shadow.corner_smoothing > 0.0 && (has_rounded_corners(shadow.shape_corner_radii)
            || (shadow.inset != 0u && has_rounded_corners(shadow.corner_radii)))) {
        return blend_color(input.color, smooth_shadow_alpha(shadow, input.position.xy) * mask_alpha);
    }

    var alpha: f32;
    if (shadow.blur_radius == 0.0) {
        let distance = quad_sdf(input.position.xy, shadow.shape_bounds, shadow.shape_corner_radii);
        alpha = saturate(0.5 - distance);
    } else {
        let center = shadow.shape_bounds.origin + shadow.shape_bounds.size / 2.0;
        let blur = PreparedBlurredRoundedRect(input.blur_shape, input.blur_r1,
                                              input.blur_exponent, input.blur_scale);
        alpha = blurred_rounded_rect(input.position.xy - center, blur);
    }

    if (shadow.inset != 0u) {
        // The inset shadow is the complement of the (blurred) hole rect, clipped to the element.
        // `saturate(0.5 - d)` gives a 1-pixel antialiased edge: d <= -0.5 -> 1, d >= 0.5 -> 0.
        alpha = 1.0 - alpha;
        let element_distance = quad_sdf(input.position.xy, shadow.bounds, shadow.corner_radii);
        alpha *= saturate(0.5 - element_distance);
    }

    return blend_color(input.color, alpha * mask_alpha);
}

// --- path tiles --- //

struct PathTile {
    paint: u32,
    curve_start: u32,
    curve_count: u32,
    backdrop: i32,
    top_left: vec2<f32>,
    bottom_right: vec2<f32>,
    reference: vec2<f32>,
    curves_top_left: vec2<f32>,
    curves_bottom_right: vec2<f32>,
}

struct PathCurve {
    p0: vec2<f32>,
    p1: vec2<f32>,
    a: vec2<f32>,
    b: vec2<f32>,
    sign: f32,
    pad: u32,
}

struct PathPaint {
    bounds: Bounds,
    content_mask: ContentMask,
    color: Background,
    even_odd: u32,
    pad: u32,
}

struct PathTileVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) tile_id: u32,
    // Inter-stage values can't be structs, so `PreparedBackground` is flattened.
    @location(1) @interpolate(flat) background_color0: vec4<f32>,
    @location(2) @interpolate(flat) background_color1: vec4<f32>,
    @location(3) @interpolate(flat) background_tag: u32,
    @location(4) @interpolate(flat) curve_box: vec4<f32>,
}

@vertex
fn vs_path_tile(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> PathTileVarying {
    let tile = load_path_tile(instance_id);
    let paint = load_path_paint(tile.paint);

    let mask_top_left = paint.content_mask.bounds.origin;
    let mask_bottom_right = paint.content_mask.bounds.origin + paint.content_mask.bounds.size;
    let top_left = clamp(tile.top_left, mask_top_left, mask_bottom_right);
    let bottom_right = clamp(tile.bottom_right, top_left, mask_bottom_right);
    let position = vec2<f32>(
        select(top_left.x, bottom_right.x, (vertex_id & 1u) != 0u),
        select(top_left.y, bottom_right.y, (vertex_id & 2u) != 0u),
    );

    var out = PathTileVarying();
    out.position = to_device_position_impl(position);
    out.tile_id = instance_id;
    out.curve_box = select(vec4<f32>(tile.curves_top_left, tile.curves_bottom_right),
        vec4<f32>(-1e30, -1e30, 1e30, 1e30), has_rounded_corners(paint.content_mask.corner_radii));
    let background = prepare_background(paint.color);
    out.background_color0 = background.color0;
    out.background_color1 = background.color1;
    out.background_tag = background.tag;
    return out;
}

// Solves a*t^2 + b*t + c = 0 for the root in [0, 1] on a monotone piece.
fn monotone_quadratic_root(a: f32, b: f32, c: f32, direction: f32) -> f32 {
    let discriminant = max(b * b - 4.0 * a * c, 0.0);
    let denominator = b + direction * sqrt(discriminant);
    if (denominator == 0.0) {
        return 0.0;
    }
    return saturate(-2.0 * c / denominator);
}

// Coverage estimate adapted from https://github.com/EricLengyel/Slug/blob/be3c13eb7d63f9e8aa5c583e42d92c374cb91d98/SlugPixelShader.hlsl
// Copyright (c) 2017 Eric Lengyel.
// Licensed under the MIT license.

// Accumulates the curve's winding along the pixel's leftward and upward rays. Like Slug, a crossing
// within half a pixel of the center counts fractionally.
fn add_curve_winding(curve: PathCurve, center: vec2<f32>, winding: ptr<function, vec2<f32>>,
    weight: ptr<function, vec2<f32>>) {
    let min_x = min(curve.p0.x, curve.p1.x);
    let max_x = max(curve.p0.x, curve.p1.x);

    if (curve.p0.y <= center.y && center.y < curve.p1.y) {
        if (max_x <= center.x - 0.5) {
            (*winding).x += curve.sign;
        } else {
            let t = monotone_quadratic_root(curve.a.y, curve.b.y, curve.p0.y - center.y, 1.0);
            let x = (curve.a.x * t + curve.b.x) * t + curve.p0.x;
            let distance = center.x - x;
            (*winding).x += curve.sign * saturate(distance + 0.5);
            (*weight).x = max((*weight).x, saturate(1.0 - 2.0 * abs(distance)));
        }
    }

    if (min_x <= center.x && center.x < max_x) {
        let direction = select(-1.0, 1.0, curve.p1.x > curve.p0.x);
        if (curve.p1.y <= center.y - 0.5) {
            (*winding).y -= curve.sign * direction;
        } else if (curve.p0.y < center.y + 0.5) {
            let t = monotone_quadratic_root(curve.a.x, curve.b.x, curve.p0.x - center.x, direction);
            let y = (curve.a.y * t + curve.b.y) * t + curve.p0.y;
            let distance = center.y - y;
            (*winding).y -= curve.sign * direction * saturate(distance + 0.5);
            (*weight).y = max((*weight).y, saturate(1.0 - 2.0 * abs(distance)));
        }
    }
}

// The backdrop gives the unlisted curves' winding along a leftward ray from the tile's reference
// corner. We need it at the current pixel, along both leftward and upward rays. Because paths are
// closed, chains of unlisted curves can only begin or end where a listed curve does. So, we can
// compute the winding at the current pixel by correcting the backdrop for each listed endpoint
// between its ray and the pixel.
fn correct_for_endpoint(endpoint: vec2<f32>, step: f32, reference: vec2<f32>, center: vec2<f32>,
    winding: ptr<function, vec2<f32>>) {
    if (endpoint.x <= reference.x) {
        (*winding).x -= step * (f32(endpoint.y <= center.y) - f32(endpoint.y <= reference.y));
    }
    if (endpoint.y <= reference.y && endpoint.x <= center.x) {
        (*winding).y += step;
    }
}

@fragment
fn fs_path_tile(input: PathTileVarying) -> @location(0) vec4<f32> {
    let center = floor(input.position.xy) + 0.5;
    if (input.background_tag == 0u
        && (any(center < input.curve_box.xy) || any(center > input.curve_box.zw))) {
        return blend_color(input.background_color0, 1.0);
    }
    let tile = load_path_tile(input.tile_id);
    let paint = load_path_paint(tile.paint);

    var winding = vec2<f32>(f32(tile.backdrop));
    var weight = vec2<f32>(0.0);
    for (var i = 0u; i < tile.curve_count; i++) {
        let curve = load_path_curve(tile.curve_start + i);
        if (min(curve.p0.x, curve.p1.x) >= center.x + 0.5) {
            break;
        }
        if (curve.p0.y < center.y + 0.5) {
            add_curve_winding(curve, center, &winding, &weight);
            correct_for_endpoint(curve.p0, curve.sign, tile.reference, center, &winding);
            correct_for_endpoint(curve.p1, -curve.sign, tile.reference, center, &winding);
        }
    }

    // Weight the winding computed by each ray by its nearest crossing's distance from the pixel center,
    // using Slug's technique.
    var coverage = max(
        abs(dot(winding, weight)) / max(weight.x + weight.y, 1.0 / 65536.0),
        min(abs(winding.x), abs(winding.y)));
    if (paint.even_odd != 0u) {
        coverage = 1.0 - abs(1.0 - fract(coverage * 0.5) * 2.0);
    } else {
        coverage = saturate(coverage);
    }

    if (coverage == 0.0) {
        return vec4<f32>(0.0);
    }

    let prepared = PreparedBackground(input.background_color0, input.background_color1,
        input.background_tag);
    let color = background_color(prepared, paint.color, paint.bounds, input.position.xy);
    return blend_color(color, coverage * content_mask_alpha(input.position.xy, paint.content_mask));
}

// --- underlines --- //

struct Underline {
    order: u32,
    wave_thickness: f32,
    bounds: Bounds,
    content_mask: ContentMask,
    color: Hsla,
    thickness: f32,
    wavy: u32,
}


struct UnderlineVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    @location(1) @interpolate(flat) underline_id: u32,
    // What the fragment stage needs of the instance, so that it doesn't read the
    // instance again for every pixel: where instances travel in a texture, that is a
    // dozen texel fetches a pixel, the costliest thing a frame does on a mobile GPU.
    @location(2) @interpolate(flat) bounds: vec4<f32>,
    // The thickness, and the wave's thickness in device pixels.
    @location(3) @interpolate(flat) thicknesses: vec2<f32>,
}

@vertex
fn vs_underline(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> UnderlineVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let underline = load_underline(instance_id);

    var out = UnderlineVarying();
    let clipped = clip_to_mask(unit_vertex, underline.bounds, underline.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    out.color = hsla_to_rgba(underline.color);
    out.underline_id = instance_id | select(0u, SIMPLE_PRIMITIVE_FLAG,
        underline.wavy == 0u && !has_rounded_corners(underline.content_mask.corner_radii))
        | select(0u, ROUNDED_MASK_FLAG, has_rounded_corners(underline.content_mask.corner_radii));
    out.bounds = vec4<f32>(underline.bounds.origin, underline.bounds.size);
    out.thicknesses = vec2<f32>(underline.thickness, underline.wave_thickness);
    return out;
}

@fragment
fn fs_underline(input: UnderlineVarying) -> @location(0) vec4<f32> {
    const WAVE_FREQUENCY: f32 = 2.0;
    const WAVE_HEIGHT_RATIO: f32 = 0.8;

    if ((input.underline_id & SIMPLE_PRIMITIVE_FLAG) != 0u) {
        return blend_color(input.color, input.color.a);
    }

    var mask_alpha = 1.0;
    if ((input.underline_id & ROUNDED_MASK_FLAG) != 0u) {
        let instance = load_underline(input.underline_id & PRIMITIVE_ID_MASK);
        mask_alpha = content_mask_alpha(input.position.xy, instance.content_mask);
        if (instance.wavy == 0u) {
            return blend_color(input.color, input.color.a * mask_alpha);
        }
    }

    var underline: Underline;
    underline.bounds = Bounds(input.bounds.xy, input.bounds.zw);
    underline.thickness = input.thicknesses.x;
    underline.wave_thickness = input.thicknesses.y;
    let half_thickness = underline.thickness * 0.5;

    let st = (input.position.xy - underline.bounds.origin) / underline.bounds.size.y - vec2<f32>(0.0, 0.5);
    let frequency = M_PI_F * WAVE_FREQUENCY * underline.wave_thickness / underline.bounds.size.y;
    let amplitude = (underline.wave_thickness * WAVE_HEIGHT_RATIO) / underline.bounds.size.y;

    let sine = sin(st.x * frequency) * amplitude;
    let dSine = cos(st.x * frequency) * amplitude * frequency;
    let distance = (st.y - sine) / sqrt(1.0 + dSine * dSine);
    let distance_in_pixels = distance * underline.bounds.size.y;
    let distance_from_top_border = distance_in_pixels - half_thickness;
    let distance_from_bottom_border = distance_in_pixels + half_thickness;
    let alpha = saturate(0.5 - max(-distance_from_bottom_border, distance_from_top_border));
    return blend_color(input.color, alpha * input.color.a * mask_alpha);
}

// --- monochrome sprites --- //

struct MonochromeSprite {
    order: u32,
    pad: u32,
    tile: AtlasTile,
    bounds: Bounds,
    content_mask: ContentMask,
    color: Hsla,
    transformation: TransformationMatrix,
}


struct MonoSpriteVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) tile_position: vec2<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) @interpolate(flat) tile_texel_centers: vec4<f32>,
    @location(3) clip_distances: vec4<f32>,
    @location(4) @interpolate(flat) sprite_id: u32,
}

@vertex
fn vs_mono_sprite(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> MonoSpriteVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let sprite = load_mono_sprite(instance_id);

    var out = MonoSpriteVarying();
    out.position = to_device_position_transformed(unit_vertex, sprite.bounds, sprite.transformation);

    out.tile_position = to_tile_position(unit_vertex, sprite.tile);
    out.color = hsla_to_rgba(sprite.color);
    out.clip_distances = distance_from_clip_rect_transformed(unit_vertex, sprite.bounds, sprite.content_mask.bounds, sprite.transformation);
    out.sprite_id = instance_id;
    out.tile_texel_centers = tile_texel_centers(sprite.tile);
    return out;
}

@fragment
fn fs_mono_sprite(input: MonoSpriteVarying) -> @location(0) vec4<f32> {
    // A sprite drawn bigger than its tile, or rotated, samples past its outermost texel centers.
    let tile_position = clamp(
        input.tile_position, input.tile_texel_centers.xy, input.tile_texel_centers.zw);
    let sample = textureSample(t_sprite, s_sprite, tile_position).r;
    let alpha_corrected = apply_contrast_and_gamma_correction(sample, input.color.rgb, gamma_params.grayscale_enhanced_contrast, gamma_params.gamma_ratios);

    // Alpha clip after using the derivatives.
    if (any(input.clip_distances < vec4<f32>(0.0))) {
        return vec4<f32>(0.0);
    }

    let sprite = load_mono_sprite(input.sprite_id);
    return blend_color(input.color,
        alpha_corrected * content_mask_alpha(input.position.xy, sprite.content_mask));
}

// --- polychrome sprites --- //

struct PolychromeSprite {
    order: u32,
    corner_smoothing: f32,
    tile: AtlasTile,
    grayscale: u32,
    opacity: f32,
    bounds: Bounds,
    content_mask: ContentMask,
    corner_radii: Corners,
}


struct PolySpriteVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) tile_position: vec2<f32>,
    @location(1) @interpolate(flat) sprite_id: u32,
    @location(2) @interpolate(flat) opacity: f32,
    @location(3) @interpolate(flat) tile_texel_centers: vec4<f32>,
    // What the fragment stage needs of the instance, so that it doesn't read the
    // instance again for every pixel: where instances travel in a texture, that is a
    // dozen texel fetches a pixel, the costliest thing a frame does on a mobile GPU.
    @location(4) @interpolate(flat) bounds: vec4<f32>,
    @location(5) @interpolate(flat) corner_radii: vec4<f32>,
    @location(6) @interpolate(flat) grayscale: u32,
    @location(7) @interpolate(flat) corner_smoothing: f32,
}

// The texture coordinates of the centers of a tile's first and last texels. Sampling between
// them never reaches past the tile, so filtering doesn't blend in what's next to it in the atlas.
fn tile_texel_centers(tile: AtlasTile) -> vec4<f32> {
    let atlas_size = vec2<f32>(textureDimensions(t_sprite, 0));
    let first = vec2<f32>(tile.bounds.origin) + 0.5;
    let last = vec2<f32>(tile.bounds.origin) + vec2<f32>(tile.bounds.size) - 0.5;
    return vec4<f32>(first, last) / atlas_size.xyxy;
}

@vertex
fn vs_poly_sprite(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> PolySpriteVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let sprite = load_poly_sprite(instance_id);

    var out = PolySpriteVarying();
    let clipped = clip_to_mask(unit_vertex, sprite.bounds, sprite.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    out.tile_position = to_tile_position(clipped.unit_vertex, sprite.tile);
    let simple = !has_rounded_corners(sprite.corner_radii) && sprite.grayscale == 0u
        && !has_rounded_corners(sprite.content_mask.corner_radii);
    out.sprite_id = instance_id | select(0u, SIMPLE_PRIMITIVE_FLAG, simple)
        | select(0u, ROUNDED_MASK_FLAG, has_rounded_corners(sprite.content_mask.corner_radii));
    out.opacity = sprite.opacity;
    out.tile_texel_centers = tile_texel_centers(sprite.tile);
    out.bounds = vec4<f32>(sprite.bounds.origin, sprite.bounds.size);
    out.corner_radii = corners_to_vec4(sprite.corner_radii);
    out.grayscale = sprite.grayscale;
    out.corner_smoothing = sprite.corner_smoothing;
    return out;
}

@fragment
fn fs_poly_sprite(input: PolySpriteVarying) -> @location(0) vec4<f32> {
    // An image drawn bigger than it is samples past its outermost texel centers.
    let tile_position = clamp(
        input.tile_position, input.tile_texel_centers.xy, input.tile_texel_centers.zw);
    var color = textureSample(t_sprite, s_sprite, tile_position);
    if ((input.sprite_id & SIMPLE_PRIMITIVE_FLAG) != 0u) {
        return blend_color(color, input.opacity);
    }

    if (input.grayscale != 0u) {
        color = vec4<f32>(vec3<f32>(dot(color.rgb, GRAYSCALE_FACTORS)), color.a);
    }
    var mask_alpha = 1.0;
    if ((input.sprite_id & ROUNDED_MASK_FLAG) != 0u) {
        let mask = load_poly_sprite(input.sprite_id & PRIMITIVE_ID_MASK).content_mask;
        mask_alpha = content_mask_alpha(input.position.xy, mask);
    }
    let distance = rounded_rect_sdf(input.position.xy, Bounds(input.bounds.xy, input.bounds.zw),
        vec4_to_corners(input.corner_radii), input.corner_smoothing);
    return blend_color(color, input.opacity * saturate(0.5 - distance) * mask_alpha);
}

// --- surfaces --- //

struct SurfaceParams {
    bounds: Bounds,
    content_mask: ContentMask,
}

@group(1) @binding(0) var<uniform> surface_locals: SurfaceParams;
@group(1) @binding(1) var t_y: texture_2d<f32>;
@group(1) @binding(2) var t_cb_cr: texture_2d<f32>;
@group(1) @binding(3) var s_surface: sampler;

const ycbcr_to_RGB = mat4x4<f32>(
    vec4<f32>( 1.0000f,  1.0000f,  1.0000f, 0.0),
    vec4<f32>( 0.0000f, -0.3441f,  1.7720f, 0.0),
    vec4<f32>( 1.4020f, -0.7141f,  0.0000f, 0.0),
    vec4<f32>(-0.7010f,  0.5291f, -0.8860f, 1.0),
);

struct SurfaceVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) texture_position: vec2<f32>,
}

@vertex
fn vs_surface(@builtin(vertex_index) vertex_id: u32) -> SurfaceVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));

    var out = SurfaceVarying();
    let clipped = clip_to_mask(unit_vertex, surface_locals.bounds, surface_locals.content_mask.bounds);
    out.position = to_device_position_impl(clipped.position);
    // The whole texture is copied, so sample at the vertex's position within the unclipped bounds.
    out.texture_position = clipped.unit_vertex;
    return out;
}

@fragment
fn fs_surface(input: SurfaceVarying) -> @location(0) vec4<f32> {
    let y_cb_cr = vec4<f32>(
        textureSampleLevel(t_y, s_surface, input.texture_position, 0.0).r,
        textureSampleLevel(t_cb_cr, s_surface, input.texture_position, 0.0).rg,
        1.0);

    return ycbcr_to_RGB * y_cb_cr;
}
