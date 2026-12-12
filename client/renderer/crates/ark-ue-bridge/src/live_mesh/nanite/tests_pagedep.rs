//! Regression tests for UE 5.8 `PageDependencies` absolute-index resolution.
//!
//! UE 5.8 (`CUE4Parse` `FCluster.cs:596`) `PageDependencies` ALWAYS stores absolute page
//! indices. `NANITE_PAGE_FLAG_RELATIVE_ENCODING` must never trigger `page_idx - raw_dep`:
//! the old `wrapping_sub` resolved cross-page vertex refs to the wrong page, snapping cliff
//! border vertices to `bounds_center` and palm frond vertices to trunk clusters at `z=0`.

use super::selection::{absolute_dependency_page, page_dependency_indices};
use super::*;

fn pagedep_state(dependencies_start: u32, dependencies_num: u16, flags: u8) -> PageStreamingState {
    PageStreamingState {
        bulk_offset: 0,
        bulk_size: 0,
        page_size: 0,
        dependencies_start,
        dependencies_num,
        max_hierarchy_depth: 0,
        flags,
    }
}

#[test]
fn page_dependencies_are_absolute_even_with_relative_encoding_flag() {
    // 6 pages; page 5 is RELATIVE_ENCODING with a single dependency whose raw
    // PageDependencies entry is 1. Absolute contract: dep_page == 1 (NOT 5 - 1 == 4).
    let mut states: Vec<PageStreamingState> = (0..6).map(|_| pagedep_state(0, 0, 0)).collect();
    states[5] = pagedep_state(0, 1, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING);
    let page_deps: Vec<u16> = vec![1];

    assert_eq!(
        page_dependency_indices(&states, &page_deps, 5),
        vec![1],
        "PageDependencies must resolve as absolute page 1, never page_idx - raw_dep (4)"
    );
    assert_eq!(absolute_dependency_page(1), 1);
}

#[test]
fn relative_encoding_parent_vertex_copies_exact_parent_position() {
    // Same page-5 -> parent-page-1 setup as above. A cross-page VertexRef with
    // RefPageIndex == 1 (1-based slot 0) must copy page 1's exact vertex, not page 4's.
    let mut states: Vec<PageStreamingState> = (0..6).map(|_| pagedep_state(0, 0, 0)).collect();
    states[5] = pagedep_state(0, 1, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING);
    let page_deps: Vec<u16> = vec![1];

    let make_cluster = |pos: [f32; 3]| DecodedNaniteCluster {
        positions: vec![pos],
        normals: vec![[0.0, 0.0, 1.0]],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]],
        uv0: vec![[0.25, 0.5]],
        uv1: None,
        indices: vec![0, 0, 0],
        material_ranges: Vec::new(),
        lod_error: 0.0,
        edge_length: 1.0,
        bounds_center: [0.0, 0.0, 0.0],
        bounds_radius: 1.0,
        flags: 0,
        group_index: 0,
    };
    let parent_pos = [42.0, -1.5, 7.25];
    let wrong_pos = [999.0, 999.0, 999.0];
    let decoded_pages: std::collections::BTreeMap<u32, DecodedNaniteCluster> =
        [(1u32, make_cluster(parent_pos)), (4u32, make_cluster(wrong_pos))]
            .into_iter()
            .collect();

    // Mirror the budgeted decoder's resolver slot math for RefPageIndex == 1.
    let st = &states[5];
    let dep_slot = (st.dependencies_start as usize) + (1usize - 1);
    let dep_page = absolute_dependency_page(page_deps[dep_slot]);
    assert_eq!(dep_page, 1, "resolver must land on absolute parent page 1, not 4");
    let copied = decoded_pages.get(&dep_page).expect("parent page 1 decoded").positions[0];
    assert_eq!(
        copied, parent_pos,
        "cross-page ref must copy the exact parent vertex position"
    );
    assert_ne!(copied, wrong_pos);
}

#[test]
fn page_dependencies_self_reference_is_filtered() {
    let mut states: Vec<PageStreamingState> = (0..6).map(|_| pagedep_state(0, 0, 0)).collect();
    states[5] = pagedep_state(0, 1, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING);
    // Raw dependency equal to the page itself must not create a self-cycle.
    assert!(page_dependency_indices(&states, &[5u16], 5).is_empty());
    // Out-of-range absolute dependency is dropped.
    assert!(page_dependency_indices(&states, &[9u16], 5).is_empty());
}
