struct Item {
    @location(0) rect: vec4f,
    @location(1) clip: vec4f,
    @location(2) fill: vec4f,
    @location(3) end: vec4f,
    @location(4) radii: vec4f,
    @location(5) border: vec4f,
    @location(6) style: vec4f,
    @location(7) screen: vec4f,
}

struct Output {
    @location(0) @interpolate(flat) rect: vec4f,
    @location(1) clip: vec4f,
    @location(2) fill: vec4f,
    @location(3) end: vec4f,
    @location(4) radii: vec4f,
    @location(5) border: vec4f,
    @location(6) @interpolate(flat) style: vec4f,
    @location(7) @interpolate(flat) screen: vec4f,
    @builtin(position) pos: vec4f,
}

@group(0) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(0) var<uniform> viewport: vec4f;

@vertex fn vertex(v: Item, @builtin(vertex_index) id: u32) -> Output {
    var out = Output(v.rect,v.clip,v.fill,v.end,v.radii,v.border,v.style,v.screen,vec4f(0));
    var corner = vec2f(f32(id & 1u), f32(id >> 1u));
    if v.screen.z < 0.0 && v.style.w < v.screen.w && (v.style.w > 0.0 || v.screen.w < 1.0) {
        let axis = v.style.yz;
        let extent = abs(axis) * v.rect.zw;
        let span = max(extent.x + extent.y, 0.001);
        let divisor = max(extent, vec2f(1.0));
        let pixel = vec2f(1.0);
        let lo = clamp((vec2f(v.style.w * span) - extent.yx - pixel) / divisor, vec2f(0), vec2f(1));
        let hi = clamp((vec2f(v.screen.w * span) + pixel) / divisor, vec2f(0), vec2f(1));
        corner = select(mix(lo, hi, corner), 1.0 - mix(hi, lo, corner), axis < vec2f(0));
    }
    let xy = v.rect.xy + v.rect.zw * corner;
    out.pos = vec4f((xy - viewport.xy) / viewport.zw * vec2f(2,-2) + vec2f(-1,1), 0, 1);
    return out;
}

@fragment fn fragment(v: Output) -> @location(0) vec4f {
    let p = v.pos.xy + viewport.xy;
    if any(p < v.clip.xy) || any(p >= v.clip.zw) { discard; }
    let local = p - v.rect.xy;
    if v.screen.z >= 0.0 {
        let coverage = textureLoad(atlas, vec2i(v.screen.zw + local), 0).r;
        return vec4f(v.fill.rgb, v.fill.a * coverage);
    }
    let halfSize = 0.5 * v.rect.zw;
    let d = local - halfSize;
    let radii = select(v.radii.xy, v.radii.wz, d.y > 0.0);
    let r = min(select(radii.x,radii.y,d.x > 0.0), min(halfSize.x,halfSize.y));
    let q = abs(d) - halfSize + r;
    let dist = length(max(q,vec2f(0))) + min(max(q.x,q.y),0.0) - r;
    var color = v.fill;
    if v.style.w < v.screen.w {
        let axis = v.style.yz;
        let span = max(dot(abs(axis), v.rect.zw), 0.001);
        let t = clamp(dot(d, axis) / span + 0.5, 0.0, 1.0);
        let start = v.style.w;
        let end = v.screen.w;
        if t < start || (t >= end && end < 1.0) { discard; }
        color = mix(v.fill, v.end, (t - start) / (end - start));
    }
    if v.style.x > 0.0 { color = mix(color,v.border,clamp(dist + v.style.x + 0.5,0.0,1.0)); }
    return vec4f(color.rgb,color.a * clamp(0.5 - dist,0.0,1.0));
}

@fragment fn composite(v: Output) -> @location(0) vec4f {
    let local = vec2i(v.pos.xy + viewport.xy - v.rect.xy);
    return textureLoad(atlas, local, 0) * v.fill.a;
}
