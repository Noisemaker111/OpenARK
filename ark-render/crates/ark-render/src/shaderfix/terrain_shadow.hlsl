// ARK's `TShadowRayTracedCS<2>`: does terrain stand between this point and the sun? Same answer, less walking.
//
// Stock walks 299 steps of 500 units toward the sun for every pixel, sky included, and reads the height map at both
// ends of every step. This one:
//   - keeps the far end of a step as the near end of the next (stock computes the same point, from the same numbers);
//   - never starts, or stops, when the rest of the ray is off the map, where a step cannot count;
//   - stops once the ray is above the highest height the map can hold and still rising;
//   - looks at the hole map only when a step crosses the ground (a hole at either end cancels that step, no other).
// The operations that decide a hit are in stock's order, so a pixel's result is the same bits.

cbuffer Globals : register(b0) { float4 C[34]; };
cbuffer View : register(b1) { float4 V[43]; };
SamplerState DepthSampler : register(s0);
SamplerState MapSampler : register(s1);
Texture2D Depth : register(t0);
Texture2D Heights : register(t1);
Texture2D Holes : register(t2);
RWTexture2D<float4> Shadow : register(u0);

static const float STEPS = 299;
// Map coordinates are good to about 1e-6; being this far outside is outside whatever the rounding.
static const float OUTSIDE = 1e-3;

float2 on_map(float3 p) {
    float2 uv = p.y * C[27].xy;
    uv = mad(p.xx, C[26].xy, uv);
    uv = mad(p.zz, C[28].xy, uv);
    uv += C[29].xy;
    return uv;
}

float height(float stored) {
    float h = mad(stored, 65535.0, -32768.0) * C[32].z;
    return mad(h, 0.0078125, C[33].z);
}

struct Point {
    float z;
    float h;
    // On the map: only a step between two such points can count.
    bool on;
};

Point at(float3 p, float2 uv) {
    Point o;
    o.z = p.z;
    o.h = 0;
    o.on = all(uv >= 0) && all(uv <= 1);
    [branch] if (o.on) o.h = height(Heights.SampleLevel(MapSampler, uv, 0).x);
    return o;
}

bool hole(float2 uv) { return 0.1 < Holes.SampleLevel(MapSampler, uv, 0).x; }

[numthreads(16, 16, 1)]
void main(uint2 id : SV_DispatchThreadID) {
    float2 pixel = float2(id * asuint(C[25].x) + asuint(C[24].xy)) + 0.5;
    float2 screen = mad(pixel, V[42].zw, -V[40].wz) / V[40].xy;
    float depth = 1.0 / mad(Depth.SampleLevel(DepthSampler, pixel * V[42].zw, 0).x, V[39].z, -V[39].w);
    float2 eye = screen * depth;
    float4 world = eye.y * V[29];
    world = mad(eye.xxxx, V[28], world);
    world = mad(depth.xxxx, V[30], world);
    world += V[31];
    float3 here = world.xyz / world.w;
    float3 start = mad(C[21].xyz, mad(C[25].y, depth, 20.0).xxx, here);
    float3 step = (mad(C[21].xyz, 150000.0, here) - start) * 0.00333333341;

    float2 uv = on_map(start);
    float2 along = step.y * C[27].xy + step.x * C[26].xy + step.z * C[28].xy;
    float2 end = uv + along * STEPS;
    // The whole ray stays past one edge of the map. (A broken position compares false and takes the long way.)
    bool misses = any(max(uv, end) < -OUTSIDE) || any(min(uv, end) > 1 + OUTSIDE);
    float top = height(1.0) + 1.0;
    float lit = 1;

    [branch] if (!misses) {
        Point a = at(start, uv);
        // Steps until the ray is past an edge and leaving, or above every possible height and rising; two to spare for rounding.
        float2 edge = (along >= 0 ? 1 + OUTSIDE - uv : -OUTSIDE - uv) / along;
        float last = STEPS;
        if (along.x != 0) last = min(last, edge.x + 2);
        if (along.y != 0) last = min(last, edge.y + 2);
        if (step.z > 0 && C[32].z >= 0) last = min(last, (top - start.z) / step.z + 2);
        [loop] for (float k = 0; k < last;) {
            k += 1.0;
            float3 p = mad(step, k, start);
            float2 next = on_map(p);
            Point b = at(p, next);
            [branch] if (a.on && b.on && ((a.z < a.h && b.h < b.z) || (a.h < a.z && b.z < b.h))) {
                if (!hole(uv) && !hole(next)) {
                    lit = 0;
                    break;
                }
            }
            a = b;
            uv = next;
        }
    }
    Shadow[id] = float4(lit, depth, lit, lit);
}
