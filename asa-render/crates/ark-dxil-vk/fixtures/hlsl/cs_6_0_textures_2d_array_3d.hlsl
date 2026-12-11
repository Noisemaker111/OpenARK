// SM 6.0 Compute Shader: Texture2D, Texture2DArray, and Texture3D Sampling + Load
// Verifies 2D, 2D-Array, and 3D image descriptors, linear & point samplers, and UAV output.

struct SampleQuery
{
    float2 uv2d;
    float  array_slice;
    float  lod;
    float3 uvw3d;
    uint   texel_x;
};

struct SampleResult
{
    float4 sample_2d;
    float4 load_2d;
    float4 sample_array;
    float4 sample_3d;
};

Texture2D<float4>      g_tex2d       : register(t0, space0);
Texture2DArray<float4> g_tex2d_array : register(t1, space0);
Texture3D<float4>      g_tex3d       : register(t2, space0);
StructuredBuffer<SampleQuery> g_queries : register(t3, space0);

SamplerState g_linear_sampler : register(s0, space0);
SamplerState g_point_sampler  : register(s1, space0);

RWStructuredBuffer<SampleResult> g_out : register(u0, space0);

[numthreads(4, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint idx = tid.x;
    SampleQuery q = g_queries[idx];

    SampleResult r;
    r.sample_2d    = g_tex2d.SampleLevel(g_linear_sampler, q.uv2d, q.lod);
    r.load_2d      = g_tex2d.Load(int3(int(q.texel_x), 0, 0));
    r.sample_array = g_tex2d_array.SampleLevel(g_point_sampler, float3(q.uv2d, q.array_slice), q.lod);
    r.sample_3d    = g_tex3d.SampleLevel(g_linear_sampler, q.uvw3d, q.lod);
    g_out[idx] = r;
}
