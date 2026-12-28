import re
p='blood-ark-client/post_volumes.blood'
s=open(p,newline='',encoding='utf-8').read(); crlf='\r\n' in s; L=s.replace('\r\n','\n').split('\n')
tag='FPropertyTag serialization (ShooterGame.exe), SeekFree theisland.umap'
ov='FSceneView::OverridePostProcessSettings (ShooterGame.exe rva 0x2c5ba00)'
cite={'PostVolume':'APostProcessVolume / FPostProcessSettings (SeekFree theisland.umap)',
'pv_setting_index':ov,'PvTag':tag,'pv_name':tag,'pv_tag':tag,'pv_tags':tag,'pv_f32':tag,'pv_vec3':tag,
'pv_object_package':tag,'pv_read_settings':ov,'pv_convex_verts':'FKAggregateGeom::ConvexElems of the brush UBodySetup (SeekFree theisland.umap)',
'pv_to_world':'FRotationMatrix / USceneComponent::ComponentToWorld (ShooterGame.pdb)','pv_export_bytes':tag,'pv_child':tag,
'pv_segment_dist_sq':'APostProcessVolume::EncompassesPoint (ShooterGame.exe rva 0x2c14490), distance to the brush hull',
'hull_distance':'APostProcessVolume::EncompassesPoint (ShooterGame.exe rva 0x2c14490), distance to the brush hull',
'post_volume_weight':'FSceneView::StartFinalPostprocessSettings (ShooterGame.exe rva 0x2c5de90)',
'pv_mix':ov,'apply_post_volumes':'FFinalPostProcessSettings::LerpTo (ShooterGame.exe rva 0x2c69ae0) / '+ov,
'bake_grade_strip':'FLUTBlenderPS<N> weighted sum (Engine/GlobalShaderCache-PCD3D_SM5.bin)',
'post_volume_key':'FSceneView::StartFinalPostprocessSettings (ShooterGame.exe rva 0x2c5de90)',
'update_post_process_at':'FSceneView::StartFinalPostprocessSettings (ShooterGame.exe rva 0x2c5de90)',
'camera_ue_position':'FSceneView::StartFinalPostprocessSettings (ShooterGame.exe rva 0x2c5de90), view location in UE units'}
i=0
while i<len(L):
    m=re.match(r'(?:pub |priv )?(?:fn|struct) (\w+)',L[i])
    if m and m.group(1) in cite:
        j=i
        while j>0 and (L[j-1].startswith('@') or L[j-1].startswith('///')): j-=1
        if not any('@derived' in x for x in L[j:i]):
            k=j
            while k<i and L[k].startswith('///'): k+=1
            L.insert(k,'/// @derived '+cite[m.group(1)]); i+=1
    i+=1
s='\n'.join(L)
if crlf: s=s.replace('\n','\r\n')
open(p,'w',newline='',encoding='utf-8').write(s)
