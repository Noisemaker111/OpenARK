def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c in pairs:
        assert b.count(a)==1,(p,a,b.count(a)); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())
edit('ground_clutter.blood',[
('''/// `r.GroundClutterRadius` default. @derived `CVarGroundClutterRadius` initializer (ShooterGame.pdb)
pub const CLUTTER_RADIUS_UU: f32 = 10000.0f32

/// `r.GroundClutterQuality` of `[GroundClutterQuality@2]` (High). @derived Engine/Config/BaseScalability.ini
pub const CLUTTER_QUALITY_HIGH: f32 = 0.75f32
''','''/// Radius stock's generator runs with at Epic clutter quality: `cb0[113].y` of its dispatches, which
/// also keep the cooked densities unscaled. @derived TGenerateClutterCS constants (stock Epic frame)
pub const CLUTTER_RADIUS_UU: f32 = 20000.0f32
'''),
('''    layer: ClutterMeshLayer,
    layer_id: u64,
    mesh_radius_uu: f32,''','''    layer: ClutterMeshLayer,
    mesh_index: u64,
    layer_id: u64,
    mesh_radius_uu: f32,'''),
('''    let density = layer.density * CLUTTER_QUALITY_HIGH
''','''    let density = layer.density
'''),
('''    let row = if density >= 1.0f32 { 0u64 } else { layer.seed }
''','''    // `cb0[6].x` of every stock dispatch: the mesh's place in its component, not `GenerationSeed`.
    let row = if density >= 1.0f32 { 0u64 } else { mesh_index % CLUTTER_RANDOM_ROWS }
'''),
('''                // Loads past the texture return zero, so seeds >= 5 stack on one spot, as in stock.
                let inside = row < CLUTTER_RANDOM_ROWS
                let at = if inside { (row * CLUTTER_MAX_PER_TILE + c) * 4u64 } else { 0u64 }
                let r0 = if inside { random[at].to_f32() / 255.0f32 } else { 0.0f32 }
                let r1 = if inside { random[at + 1u64].to_f32() / 255.0f32 } else { 0.0f32 }
                let r2 = if inside { random[at + 2u64].to_f32() / 255.0f32 } else { 0.0f32 }
                let r3 = if inside { random[at + 3u64].to_f32() / 255.0f32 } else { 0.0f32 }
''','''                let at = (row * CLUTTER_MAX_PER_TILE + c) * 4u64
                let r0 = random[at].to_f32() / 255.0f32
                let r1 = random[at + 1u64].to_f32() / 255.0f32
                let r2 = random[at + 2u64].to_f32() / 255.0f32
                let r3 = random[at + 3u64].to_f32() / 255.0f32
'''),
('''    layer: ClutterMeshLayer,
    layer_id: u64,
    view_x: f32,''','''    layer: ClutterMeshLayer,
    mesh_index: u64,
    layer_id: u64,
    view_x: f32,'''),
('''        land, random, layer, layer_id, mesh_radius,''','''        land, random, layer, mesh_index, layer_id, mesh_radius,'''),
('''random.view_of(), layer, set.layer_id,''','''random.view_of(), layer, mi, set.layer_id,'''),
])
