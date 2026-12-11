// SM 6.0 Vertex Shader: UE5-style material mesh input with POSITION, TEXCOORD0, COLOR0 + CBV transform.

cbuffer ViewParams : register(b0, space0)
{
    float4 g_pos_scale_offset; // xy = scale, zw = offset
    float4 g_uv_scale_offset;  // xy = uv scale, zw = uv offset
};

struct VsIn
{
    float4 pos   : POSITION;
    float2 uv    : TEXCOORD0;
    float4 color : COLOR0;
};

struct VsOut
{
    float4 pos   : SV_Position;
    float2 uv    : TEXCOORD0;
    float4 color : COLOR0;
};

VsOut main(VsIn input)
{
    VsOut o;
    o.pos = float4(
        input.pos.x * g_pos_scale_offset.x + g_pos_scale_offset.z,
        input.pos.y * g_pos_scale_offset.y + g_pos_scale_offset.w,
        input.pos.z,
        1.0
    );
    o.uv = input.uv * g_uv_scale_offset.xy + g_uv_scale_offset.zw;
    o.color = input.color;
    return o;
}
