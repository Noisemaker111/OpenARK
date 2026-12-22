// The farthest depth in every 8, 16, 32 and 64 pixel square of the finished early-depth image, in one pass.
// The four levels sit under each other in one image. Depth is reversed (1 = near), so the farthest is the smallest.
cbuffer View : register(b0)
{
    row_major float4x4 ToClip;
    float3 Shift;
    uint Slots;
    uint2 Size;
    uint2 Tiles; // 8-pixel squares across and down, rounded up to whole 64-pixel squares
    uint Inspect;
};
Texture2D<float> Depth : register(t0);
RWTexture2D<float> Farthest : register(u0);
groupshared float Held[64];

[numthreads(8, 8, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint at : SV_GroupIndex)
{
    uint2 tile = group.xy * 8 + local.xy;
    float farthest = 1;
    for (uint y = 0; y < 8; y++)
        for (uint x = 0; x < 8; x++)
            farthest = min(farthest, Depth[min(tile * 8 + uint2(x, y), Size - 1)]);
    Farthest[tile] = farthest;
    Held[at] = farthest;
    uint top = Tiles.y;
    [unroll] for (uint step = 2; step <= 8; step *= 2)
    {
        GroupMemoryBarrierWithGroupSync();
        uint half_step = step / 2;
        if (all(local.xy % step == 0))
        {
            float f = min(min(Held[at], Held[at + half_step]), min(Held[at + half_step * 8], Held[at + half_step * 9]));
            Held[at] = f;
            Farthest[uint2(0, top) + tile / step] = f;
        }
        top += Tiles.y / step;
    }
}
