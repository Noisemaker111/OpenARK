// SM 6.0 Compute Shader: Wave Intrinsics (Subgroup operations)
// Tests WaveGetLaneIndex, WaveGetLaneCount, WaveActiveSum, WavePrefixSum,
// WaveActiveMin, WaveActiveMax, and WaveReadLaneFirst.

struct WaveResult
{
    uint lane_index;
    uint lane_count;
    uint active_sum;
    uint prefix_sum;
    uint active_min;
    uint active_max;
    uint first_lane_val;
    uint thread_id;
};

StructuredBuffer<uint>         g_values : register(t0, space0);
RWStructuredBuffer<WaveResult> g_out    : register(u0, space0);

[numthreads(32, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint idx = tid.x;
    uint v = g_values[idx];

    WaveResult r;
    r.lane_index     = WaveGetLaneIndex();
    r.lane_count     = WaveGetLaneCount();
    r.active_sum     = WaveActiveSum(v);
    r.prefix_sum     = WavePrefixSum(v);
    r.active_min     = WaveActiveMin(v);
    r.active_max     = WaveActiveMax(v);
    r.first_lane_val = WaveReadLaneFirst(v);
    r.thread_id      = idx;
    g_out[idx] = r;
}
