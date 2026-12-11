// SM 6.5 Mesh Shader: Emits a single colored triangle from a StructuredBuffer cluster descriptor
// Mirrors UE5 Nanite mesh-shader rasterization stage.

struct ClusterVert
{
    float4 pos;
    float4 color;
};

struct MeshVertOut
{
    float4 pos   : SV_Position;
    float4 color : COLOR0;
};

StructuredBuffer<ClusterVert> g_cluster_verts : register(t0, space0);

[numthreads(3, 1, 1)]
[outputtopology("triangle")]
void main(
    uint gtid : SV_GroupThreadID,
    out vertices MeshVertOut out_verts[3],
    out indices uint3 out_tris[1])
{
    SetMeshOutputCounts(3, 1);

    ClusterVert v = g_cluster_verts[gtid];
    out_verts[gtid].pos = v.pos;
    out_verts[gtid].color = v.color;

    if (gtid == 0)
    {
        out_tris[0] = uint3(0, 1, 2);
    }
}
