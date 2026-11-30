#version 450
layout(set = 0, binding = 0) uniform texture2D _ht_input_tex;
layout(set = 0, binding = 1) uniform sampler _ht_input_samp;
layout(set = 0, binding = 2) uniform _HtEffectUniforms {
    vec2 resolution;
    vec2 input_resolution;
    float time;
    float time_delta;
    uint frame;
    uint param_count;
    vec4 params[4];
} _ht_u;

float _ht_param(uint idx) {
    return _ht_u.params[idx / 4u][idx % 4u];
}

vec4 _ht_unpack_rgb(float v) {
    uint u = uint(max(v, 0.0) + 0.5);
    return vec4(
        float((u >> 16u) & 255u) / 255.0,
        float((u >> 8u) & 255u) / 255.0,
        float(u & 255u) / 255.0,
        1.0
    );
}

struct _HtChannel0 {
    int _tag;
};
const _HtChannel0 iChannel0 = _HtChannel0(0);

vec4 texture(_HtChannel0 ch, vec2 uv) {
    return texture(sampler2D(_ht_input_tex, _ht_input_samp), vec2(uv.x, 1.0 - uv.y));
}

vec4 texture(_HtChannel0 ch, vec2 uv, float bias) {
    return texture(sampler2D(_ht_input_tex, _ht_input_samp), vec2(uv.x, 1.0 - uv.y), bias);
}

vec4 textureLod(_HtChannel0 ch, vec2 uv, float lod) {
    return textureLod(sampler2D(_ht_input_tex, _ht_input_samp), vec2(uv.x, 1.0 - uv.y), lod);
}

ivec2 textureSize(_HtChannel0 ch, int lod) {
    return textureSize(sampler2D(_ht_input_tex, _ht_input_samp), lod);
}

vec4 texelFetch(_HtChannel0 ch, ivec2 p, int lod) {
    ivec2 sz = textureSize(sampler2D(_ht_input_tex, _ht_input_samp), lod);
    return texelFetch(sampler2D(_ht_input_tex, _ht_input_samp), ivec2(p.x, sz.y - 1 - p.y), lod);
}

vec3 iResolution;
float iTime;
float iTimeDelta;
float iFrameRate;
int iFrame;
vec4 iMouse;
vec4 iDate;
vec4 iCurrentCursor;
vec4 iPreviousCursor;
vec4 iCurrentCursorColor;
vec4 iPreviousCursorColor;
float iTimeCursorChange;
float iFocus;
vec3 iChannelResolution[4];
float iChannelTime[4];
