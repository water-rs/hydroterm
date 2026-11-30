
layout(location = 0) out vec4 _ht_frag_out;

void main() {
    vec2 R = _ht_u.resolution;
    iResolution = vec3(R, 1.0);
    iTime = _ht_u.time;
    iTimeDelta = _ht_u.time_delta;
    iFrameRate = _ht_u.time_delta > 0.0001 ? (1.0 / _ht_u.time_delta) : 60.0;
    iFrame = int(_ht_u.frame);

    float mx = _ht_param(0u) * R.x;
    float my = _ht_param(1u) * R.y;
    float mcx = _ht_param(2u) * R.x;
    float mcy = _ht_param(3u) * R.y;
    iMouse = vec4(mx, my, mcx, mcy);

    iCurrentCursor = vec4(
        _ht_param(4u) * R.x,
        _ht_param(5u) * R.y,
        _ht_param(6u) * R.x,
        _ht_param(7u) * R.y
    );

    float prev_wh = max(_ht_param(10u), 0.0);
    float prev_qw = floor((prev_wh + 0.5) / 4096.0);
    float prev_qh = mod(floor(prev_wh + 0.5), 4096.0);
    iPreviousCursor = vec4(
        _ht_param(8u) * R.x,
        _ht_param(9u) * R.y,
        (prev_qw / 4095.0) * R.x,
        (prev_qh / 4095.0) * R.y
    );

    iCurrentCursorColor = _ht_unpack_rgb(_ht_param(11u));
    iPreviousCursorColor = _ht_unpack_rgb(_ht_param(12u));
    iTimeCursorChange = _ht_param(13u);

    uint ymd_focus = uint(max(_ht_param(14u), 0.0) + 0.5);
    iFocus = float(ymd_focus & 1u);
    uint ymd = ymd_focus >> 1u;
    uint day = ymd & 31u;
    uint month = (ymd >> 5u) & 15u;
    uint year = ymd >> 9u;
    float secs = mod(max(_ht_param(15u) + _ht_u.time, 0.0), 86400.0);
    iDate = vec4(float(year), float(month), float(day), secs);

    vec3 ch0 = vec3(_ht_u.input_resolution, 1.0);
    iChannelResolution[0] = ch0;
    iChannelResolution[1] = ch0;
    iChannelResolution[2] = ch0;
    iChannelResolution[3] = ch0;
    iChannelTime[0] = _ht_u.time;
    iChannelTime[1] = _ht_u.time;
    iChannelTime[2] = _ht_u.time;
    iChannelTime[3] = _ht_u.time;

    vec2 fragCoord = vec2(gl_FragCoord.x, R.y - gl_FragCoord.y);
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, fragCoord);
    _ht_frag_out = color;
}
