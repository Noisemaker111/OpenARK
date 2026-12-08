//! UE4 UStaticMesh and UStaticMeshComponent manual construction and teardown.
use super::geometry::*;
use super::*;

// ---------------------------------------------------------------------------
// Engine UStaticMesh + UStaticMeshComponent builder (Game Thread only!)
// ---------------------------------------------------------------------------
pub(super) unsafe fn build_engine_static_mesh(fns: &EngineFns, cls: &CachedClasses, data: &MergedChunkData) -> *mut c_void {
    let pkg = unsafe { (fns.get_transient_package)() };
    if pkg.is_null() || cls.sm.is_null() {
        return core::ptr::null_mut();
    }
    let mesh = unsafe {
        (fns.static_construct_object)(
            cls.sm,
            pkg,
            0, // NAME_None
            RF_TRANSIENT | RF_ROOT_SET,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )
    };
    if mesh.is_null() {
        return core::ptr::null_mut();
    }

    // Allocate and construct FStaticMeshRenderData + 1 FStaticMeshLODResources using engine GMalloc.
    let rd = unsafe { (fns.malloc)(SIZEOF_SM_RENDER_DATA, 16) };
    if rd.is_null() {
        return core::ptr::null_mut();
    }
    unsafe { (fns.rd_ctor)(rd) };

    let lod = unsafe { (fns.malloc)(SIZEOF_SM_LOD_RESOURCES, 16) };
    if lod.is_null() {
        return core::ptr::null_mut();
    }
    unsafe { (fns.lod_ctor)(lod) };

    // rd->LODResources (TIndirectArray<FStaticMeshLODResources> at +0x10) = 1 element pointing to `lod`.
    let lod_arr = unsafe { (fns.malloc)(8, 8) } as *mut *mut c_void;
    unsafe {
        *lod_arr = lod;
        *((rd as usize + OFF_RD_LOD_RESOURCES) as *mut *mut *mut c_void) = lod_arr;
        *((rd as usize + OFF_RD_LOD_RESOURCES + 8) as *mut i32) = 1;
        *((rd as usize + OFF_RD_LOD_RESOURCES + 12) as *mut i32) = 1;
        // ScreenSize[0] = 1.0f, rest 0.0f
        *((rd as usize + OFF_RD_SCREEN_SIZE) as *mut f32) = 1.0;
        // Bounds (+0x6C)
        *((rd as usize + OFF_RD_BOUNDS) as *mut FBoxSphereBounds) = data.bounds;
    }

    let num_verts = data.positions.len() as u32;

    // 1. PositionVertexBuffer (+0x68)
    let pos_vb = (lod as usize + OFF_LOD_POS_VB) as *mut c_void;
    unsafe {
        (fns.pos_vb_alloc)(pos_vb, 0);
        let vdata = *((pos_vb as usize + 0x38) as *const *mut c_void);
        let vt = *(vdata as *const *const usize);
        let resize: unsafe extern "system" fn(*mut c_void, u32) = core::mem::transmute(*vt.add(1));
        let get_ptr: unsafe extern "system" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*vt.add(3));
        resize(vdata, num_verts);
        let dst = get_ptr(vdata);
        *((pos_vb as usize + 0x40) as *mut *mut u8) = dst;
        *((pos_vb as usize + 0x48) as *mut u32) = 12;
        *((pos_vb as usize + 0x4C) as *mut u32) = num_verts;
        core::ptr::copy_nonoverlapping(
            data.positions.as_ptr() as *const u8,
            dst,
            data.positions.len() * 12,
        );
    }

    // 2. FStaticMeshVertexBuffer (+0x08)
    let sm_vb = (lod as usize + OFF_LOD_SM_VB) as *mut c_void;
    unsafe {
        *((sm_vb as usize + 0x40) as *mut u32) = data.num_uvs;
        *((sm_vb as usize + 0x58) as *mut u8) = if data.full_precision_uvs { 1 } else { 0 };
        (fns.sm_vb_alloc)(sm_vb, 0);
        let vdata = *((sm_vb as usize + 0x38) as *const *mut c_void);
        let vt = *(vdata as *const *const usize);
        let resize: unsafe extern "system" fn(*mut c_void, u32) = core::mem::transmute(*vt.add(1));
        let get_stride: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vt.add(2));
        let get_ptr: unsafe extern "system" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*vt.add(3));
        resize(vdata, num_verts);
        let stride = get_stride(vdata) as usize;
        let dst = get_ptr(vdata);
        *((sm_vb as usize + 0x48) as *mut *mut u8) = dst;
        *((sm_vb as usize + 0x50) as *mut u32) = stride as u32;
        *((sm_vb as usize + 0x54) as *mut u32) = num_verts;

        let uv_stride = stride - 8;
        for vi in 0..data.positions.len() {
            let vptr = dst.add(vi * stride);
            core::ptr::copy_nonoverlapping(data.tangents_x[vi].as_ptr(), vptr, 4);
            core::ptr::copy_nonoverlapping(data.tangents_z[vi].as_ptr(), vptr.add(4), 4);
            core::ptr::copy_nonoverlapping(
                data.uvs.as_ptr().add(vi * uv_stride),
                vptr.add(8),
                uv_stride,
            );
        }
    }

    // 3. FColorVertexBuffer (+0xB8) if any constituent mesh used vertex colors
    if let Some(ref cols) = data.colors {
        let color_vb = (lod as usize + OFF_LOD_COLOR_VB) as *mut c_void;
        unsafe { (fns.color_vb_init)(color_vb, cols.as_ptr() as *const u8, cols.len() as u32, 4) };
    }

    // 4. FRawStaticIndexBuffer (+0x108) via engine SetIndices(TArray<u32>, AutoDetect=0)
    unsafe {
        let idx_count = data.indices.len();
        let tmp_buf = (fns.malloc)(idx_count * 4, 16) as *mut u32;
        core::ptr::copy_nonoverlapping(data.indices.as_ptr(), tmp_buf, idx_count);
        let tarr = TArrayU32 {
            data: tmp_buf,
            num: idx_count as i32,
            max: idx_count as i32,
        };
        let idx_buf = (lod as usize + OFF_LOD_INDEX_BUF) as *mut c_void;
        (fns.idx_set_indices)(idx_buf, &tarr, 0); // EIndexBufferStride::AutoDetect
        (fns.free)(tmp_buf as *mut c_void);
    }

    // 5. lod->Sections (+0x678)
    unsafe {
        let n_sec = data.sections.len();
        let sec_buf = (fns.malloc)(n_sec * core::mem::size_of::<FStaticMeshSection>(), 8)
            as *mut FStaticMeshSection;
        core::ptr::copy_nonoverlapping(data.sections.as_ptr(), sec_buf, n_sec);
        *((lod as usize + OFF_LOD_SECTIONS) as *mut *mut FStaticMeshSection) = sec_buf;
        *((lod as usize + OFF_LOD_SECTIONS + 8) as *mut i32) = n_sec as i32;
        *((lod as usize + OFF_LOD_SECTIONS + 12) as *mut i32) = n_sec as i32;
    }

    // 6. mesh->Materials (+0x50)
    unsafe {
        let n_mat = data.materials.len();
        let mat_buf = (fns.malloc)(n_mat * 8, 8) as *mut usize;
        core::ptr::copy_nonoverlapping(data.materials.as_ptr(), mat_buf, n_mat);
        *((mesh as usize + OFF_SM_MATERIALS) as *mut *mut usize) = mat_buf;
        *((mesh as usize + OFF_SM_MATERIALS + 8) as *mut i32) = n_mat as i32;
        *((mesh as usize + OFF_SM_MATERIALS + 12) as *mut i32) = n_mat as i32;
    }

    // 7. Attach RenderData (+0x40) and initialize RHI resources (guarded against self-caching)
    unsafe {
        *((mesh as usize + OFF_SM_RENDER_DATA) as *mut *mut c_void) = rd;
    }
    BUILDING_MERGED.with(|b| b.set(true));
    unsafe { (fns.sm_init_res)(mesh) };
    BUILDING_MERGED.with(|b| b.set(false));

    mesh
}

pub(super) unsafe fn release_engine_static_mesh(fns: &EngineFns, mesh: *mut c_void) {
    if mesh.is_null() {
        return;
    }
    unsafe {
        (fns.sm_rel_res)(mesh);
        // Clear RF_RootSet so UE4 GC destroys the mesh once ReleaseResourcesFence completes.
        let flags_ptr = (mesh as usize + OFF_UOBJ_FLAGS) as *mut u32;
        *flags_ptr &= !RF_ROOT_SET;
    }
}

pub(super) unsafe fn create_chunk_component(
    fns: &EngineFns,
    cls: &CachedClasses,
    world: *mut c_void,
    origin: [f32; 3],
    cast_shadow: bool,
    mesh: *mut c_void,
) -> *mut c_void {
    let pkg = unsafe { (fns.get_transient_package)() };
    if pkg.is_null() || cls.smc.is_null() || world.is_null() {
        return core::ptr::null_mut();
    }
    let comp = unsafe {
        (fns.static_construct_object)(
            cls.smc,
            pkg,
            0,
            RF_TRANSIENT | RF_ROOT_SET,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )
    };
    if comp.is_null() {
        return core::ptr::null_mut();
    }
    unsafe {
        (fns.set_collision_enabled)(comp, 0); // NoCollision — original actors keep full PhysX collision
        (fns.set_mobility)(comp, 0);          // EComponentMobility::Static
        (fns.set_cast_shadow)(comp, if cast_shadow { 1 } else { 0 });
        *((comp as usize + OFF_SCENE_REL_LOC) as *mut [f32; 3]) = origin;
        (fns.set_static_mesh)(comp, mesh);
        (fns.register_comp)(comp, world);
    }
    comp
}

pub(super) unsafe fn destroy_chunk_component(fns: &EngineFns, comp: *mut c_void, mesh: *mut c_void) {
    if !comp.is_null() {
        unsafe {
            (fns.set_static_mesh)(comp, core::ptr::null_mut());
            (fns.unregister_comp)(comp);
            let flags_ptr = (comp as usize + OFF_UOBJ_FLAGS) as *mut u32;
            *flags_ptr &= !RF_ROOT_SET;
        }
    }
    if !mesh.is_null() {
        unsafe { release_engine_static_mesh(fns, mesh) };
    }
}

// ---------------------------------------------------------------------------
