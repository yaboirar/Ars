// Draws the interface over the video. Compiled ahead of time, so Ars does not have to load the
// compiler of Windows at every start:
//   fxc /T vs_4_0 /E vertex /O3 /Qstrip_reflect /Qstrip_debug overlay.hlsl /Fo overlay.vs.cso
//   fxc /T ps_4_0 /E pixel  /O3 /Qstrip_reflect /Qstrip_debug overlay.hlsl /Fo overlay.ps.cso
Texture2D interface_picture : register(t0);
SamplerState as_it_is : register(s0);

struct Corner {
    float4 place : SV_Position;
    float2 at : TEXCOORD0;
};

// One triangle that is bigger than the window.
Corner vertex(uint id : SV_VertexID) {
    Corner corner;
    corner.at = float2((id << 1) & 2, id & 2);
    corner.place = float4(corner.at * float2(2, -2) + float2(-1, 1), 0, 1);
    return corner;
}

float4 pixel(Corner corner) : SV_Target {
    return interface_picture.Sample(as_it_is, corner.at);
}
