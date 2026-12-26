// Turns a decoded picture into the colors of the screen, as large as it is shown. The driver can
// do that too, but takes several times as long when the picture gets smaller. Compiled ahead of
// time, like `overlay.hlsl`:
//   fxc /T ps_4_0 /E pixel /O3 /Qstrip_reflect /Qstrip_debug video.hlsl /Fo video.ps.cso
// The decoder keeps its pictures in the layers of one texture. A view shows one of them.
Texture2DArray<float> light : register(t0);
Texture2DArray<float2> color : register(t1);
SamplerState mixed : register(s0);

cbuffer Look : register(b0) {
    // How much of the light and the two colors goes into each color of the screen, and what is added.
    float4 red;
    float4 green;
    float4 blue;
    // The part of the texture that is the picture, and the middle of its last pixel.
    float2 part;
    float2 last;
    // One pixel of the texture, and how far apart the four places are that are mixed.
    float2 texel;
    float2 apart;
};

struct Corner {
    float4 place : SV_Position;
    float2 at : TEXCOORD0;
};

float light_at(float2 at) {
    return light.SampleLevel(mixed, float3(min(at, last), 0), 0);
}

float4 pixel(Corner corner) : SV_Target {
    float2 at = corner.at * part;
    float4 look = float4(0, 0, 0, 1);
    [branch] if (apart.x + apart.y > 0) {
        float2 other = float2(apart.x, -apart.y);
        look.x = (light_at(at + apart) + light_at(at - apart) + light_at(at + other)
            + light_at(at - other)) * 0.25;
    } else {
        look.x = light_at(at);
    }
    // There is one color for four pixels, and it belongs to the left ones.
    float2 color_at = min(at + float2(texel.x * 0.5, 0), last - texel * 0.5);
    look.yz = color.SampleLevel(mixed, float3(color_at, 0), 0);
    return float4(dot(red, look), dot(green, look), dot(blue, look), 1);
}
