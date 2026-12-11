// SM 6.2 Compute Shader: Raw ByteAddressBuffer + RWByteAddressBuffer + Embedded Root Signature (RTS0)
// Exercises embedded root constants, raw byte loads/stores, and 32-bit integer arithmetic.

#define RAW_ROOT_SIG \
    "RootConstants(num32BitConstants=4, b0, space=0), " \
    "SRV(t0, space=0), " \
    "UAV(u0, space=0)"

cbuffer RootConsts : register(b0, space0)
{
    uint g_add_const;
    uint g_mul_const;
    uint g_count;
    uint g_xor_const;
};

ByteAddressBuffer   g_raw_in  : register(t0, space0);
RWByteAddressBuffer g_raw_out : register(u0, space0);

[RootSignature(RAW_ROOT_SIG)]
[numthreads(8, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint idx = tid.x;
    if (idx >= g_count)
    {
        return;
    }

    uint byte_offset = idx * 16u;
    uint4 vals = g_raw_in.Load4(byte_offset);
    uint4 out_vals;
    out_vals.x = (vals.x * g_mul_const) + g_add_const;
    out_vals.y = (vals.y ^ g_xor_const) + idx;
    out_vals.z = (vals.z & 0x00FF00FFu) | ((vals.w & 0x00FF00FFu) << 8u);
    out_vals.w = vals.x + vals.y + vals.z + vals.w;
    g_raw_out.Store4(byte_offset, out_vals);
}
