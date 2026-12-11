// SM 6.0 Compute Shader: ALU + CBV + StructuredBuffer SRV + RWStructuredBuffer UAV
// Tests transcendental math, FMA, integer/bitwise ops, branching, CBV uniforms,
// StructuredBuffer reads, and RWStructuredBuffer writes.

struct Params
{
    float scale;
    float bias;
    uint  count;
    uint  xor_mask;
    float4 weights;
};

cbuffer CbParams : register(b0, space0)
{
    Params g_params;
};

struct InputItem
{
    float4 v;
    uint   flags;
    float  exponent;
    uint2  pad;
};

struct OutputItem
{
    float4 result;
    uint   mixed_bits;
    float  dot_val;
    float  mag;
    uint   branch_tag;
};

StructuredBuffer<InputItem>   g_input  : register(t0, space0);
RWStructuredBuffer<OutputItem> g_output : register(u0, space0);

[numthreads(8, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint idx = tid.x;
    if (idx >= g_params.count)
    {
        return;
    }

    InputItem item = g_input[idx];
    float4 scaled = item.v * g_params.scale + g_params.bias;
    float d = dot(scaled, g_params.weights);
    float m = sqrt(max(dot(scaled.xyz, scaled.xyz), 0.0001));

    uint tag = 0u;
    float4 out_v = scaled;
    if ((item.flags & 1u) != 0u)
    {
        out_v = abs(scaled) + float4(0.5, 1.0, 1.5, 2.0);
        tag = 10u;
    }
    else
    {
        out_v = scaled * 0.5 - float4(0.25, 0.5, 0.75, 1.0);
        tag = 20u;
    }

    uint mixed = ((item.flags ^ g_params.xor_mask) << 2u) | (idx & 3u);

    OutputItem res;
    res.result = out_v;
    res.mixed_bits = mixed;
    res.dot_val = d;
    res.mag = m;
    res.branch_tag = tag;
    g_output[idx] = res;
}
