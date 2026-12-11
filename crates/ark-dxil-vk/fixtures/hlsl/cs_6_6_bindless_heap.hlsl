// SM 6.6 Compute Shader: Bindless Dynamic Resource & Sampler Descriptor Heaps
// Uses HLSL 2021 / SM 6.6 ResourceDescriptorHeap[] and SamplerDescriptorHeap[] directly,
// mirroring UE5 Nanite/Lumen/D3D12 bindless shader execution.

#define BINDLESS_ROOT_SIG \
    "RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | SAMPLER_HEAP_DIRECTLY_INDEXED), " \
    "RootConstants(num32BitConstants=8, b0, space=0)"

cbuffer BindlessIndices : register(b0, space0)
{
    uint g_srv_buf_idx;
    uint g_srv_tex_idx;
    uint g_uav_buf_idx;
    uint g_sampler_idx;
    uint g_count;
    float g_scale;
    uint g_pad0;
    uint g_pad1;
};

[RootSignature(BINDLESS_ROOT_SIG)]
[numthreads(4, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint idx = tid.x;
    if (idx >= g_count)
    {
        return;
    }

    StructuredBuffer<float4> in_buf = ResourceDescriptorHeap[g_srv_buf_idx];
    Texture2D<float4> in_tex = ResourceDescriptorHeap[g_srv_tex_idx];
    RWStructuredBuffer<float4> out_buf = ResourceDescriptorHeap[g_uav_buf_idx];
    SamplerState samp = SamplerDescriptorHeap[g_sampler_idx];

    float4 v = in_buf[idx];
    float2 uv = float2((float(idx) + 0.5) / float(g_count), 0.5);
    float4 t = in_tex.SampleLevel(samp, uv, 0.0);

    out_buf[idx] = v * g_scale + t;
}
