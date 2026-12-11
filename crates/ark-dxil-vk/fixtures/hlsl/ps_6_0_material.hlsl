// SM 6.0 Pixel Shader: Custom UV blend + Texture2D albedo + packed ColorizationMask + vertex color.
// Directly models the UE5 material graph behavior that name-guessing substitutes fail to reproduce.

cbuffer MaterialParams : register(b0, space0)
{
    float4 g_tint_region_r;
    float4 g_tint_region_g;
    float4 g_emissive_boost;
};

Texture2D<float4> g_albedo_tex : register(t0, space0);
Texture2D<float4> g_mask_tex   : register(t1, space0);
SamplerState      g_sampler    : register(s0, space0);

struct PsIn
{
    float4 pos   : SV_Position;
    float2 uv    : TEXCOORD0;
    float4 color : COLOR0;
};

float4 main(PsIn input) : SV_Target0
{
    float4 base_col = g_albedo_tex.Sample(g_sampler, input.uv);
    float4 mask = g_mask_tex.Sample(g_sampler, input.uv);

    float3 blended = base_col.rgb;
    blended = lerp(blended, blended * g_tint_region_r.rgb, mask.r);
    blended = lerp(blended, blended * g_tint_region_g.rgb, mask.g);
    blended = blended * input.color.rgb + g_emissive_boost.rgb * mask.b;

    return float4(blended, base_col.a * input.color.a);
}
