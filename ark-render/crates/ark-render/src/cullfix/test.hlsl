// Asks of every recorded draw: which of its boxes are wholly behind what the early-depth pass already drew? The draw
// runs from the first plant of the first box that may show to the last plant of the last one, or with no instances.
// A box's nearest corner is compared with the farthest pixel under it, so plants are dropped only when no pixel of them
// could have passed the depth test.
cbuffer View : register(b0)
{
    row_major float4x4 ToClip;
    float3 Shift;
    uint Slots;
    uint2 Size;
    uint2 Tiles;
    uint Inspect; // also write what was dropped, before and after, so it can be drawn and their pixels counted
};
struct Slot
{
    uint indices, instances, first_index, base_vertex;
    uint first_instance, first_box, boxes, unused;
};
struct Box
{
    float3 centre, half_size;
    uint first, last; // the plants inside; a draw's boxes are in plant order
};
StructuredBuffer<Slot> Draws : register(t0);
StructuredBuffer<Box> Boxes : register(t1);
Texture2D<float> Farthest : register(t2);
RWByteAddressBuffer Args : register(u0);
static const uint MAX_SLOTS = 16384;

bool may_show(Box b)
{
    float2 lo = 1e9, hi = -1e9;
    float nearest = 0;
    [unroll] for (uint i = 0; i < 8; i++)
    {
        float3 side = float3(i & 1 ? 1 : -1, i & 2 ? 1 : -1, i & 4 ? 1 : -1);
        float4 p = mul(float4(b.centre + b.half_size * side + Shift, 1), ToClip);
        if (!(p.w > p.z && p.w > 0))
            return true; // reaches the camera's near plane, or is not a number
        lo = min(lo, p.xy / p.w);
        hi = max(hi, p.xy / p.w);
        nearest = max(nearest, p.z / p.w);
    }
    nearest = nearest * 1.00001 + 2.4e-7; // rounding here and in a 24-bit depth image
    float2 a = float2(lo.x * 0.5 + 0.5, 0.5 - hi.y * 0.5) * Size - 1.5;
    float2 z = float2(hi.x * 0.5 + 0.5, 0.5 - lo.y * 0.5) * Size + 1.5;
    if (any(z < 0) || any(a >= float2(Size)))
        return true;
    uint2 from = uint2(max(a, 0)), to = min(uint2(z), Size - 1);
    uint span = max(to.x - from.x, to.y - from.y), level = 0, top = 0;
    [unroll] for (uint l = 0; l < 3; l++)
        if (span > (24u << l))
        {
            top += Tiles.y >> l;
            level = l + 1;
        }
    from >>= 3 + level;
    to >>= 3 + level;
    [loop] for (uint y = from.y; y <= to.y; y++)
        [loop] for (uint x = from.x; x <= to.x; x++)
            if (Farthest[uint2(x, top + y)] <= nearest)
                return true;
    return false;
}

void draw(uint at, Slot s, uint first, uint end)
{
    Args.Store4(at * 20, uint4(s.indices, end - first, s.first_index, s.base_vertex));
    Args.Store(at * 20 + 16, first);
}

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= Slots)
        return;
    Slot s = Draws[id.x];
    uint first = s.first_instance, end = first + s.instances;
    const uint all = end;
    if (s.boxes > 0)
    {
        uint from = 0, to = s.boxes;
        [loop] while (from < to && !may_show(Boxes[s.first_box + from]))
            from++;
        [loop] while (to > from + 1 && !may_show(Boxes[s.first_box + to - 1]))
            to--;
        if (from == to)
            end = first;
        else
        {
            first = max(first, Boxes[s.first_box + from].first);
            uint last = Boxes[s.first_box + to - 1].last;
            end = last < end ? last + 1 : end;
            // A range that makes no sense must never become more plants than were recorded: billions of them stop the card.
            if (first >= end)
            {
                uint seen, note = MAX_SLOTS * 60;
                Args.InterlockedAdd(note, 1, seen);
                if (seen == 0)
                {
                    Args.Store4(note + 4, uint4(id.x, s.first_instance, s.instances, s.first_box));
                    Args.Store4(note + 20, uint4(s.boxes, from, to, Slots));
                    Args.Store4(note + 36, uint4(Boxes[s.first_box + from].first, Boxes[s.first_box + from].last, Boxes[s.first_box + to - 1].first, last));
                }
                first = s.first_instance;
                end = all;
            }
        }
    }
    draw(id.x, s, first, end);
    if (Inspect)
    {
        draw(MAX_SLOTS + id.x, s, s.first_instance, first == end ? all : first);
        draw(MAX_SLOTS * 2 + id.x, s, end, first == end ? end : all);
    }
}
