    use super::*;

    #[test]
    fn parses_smaps_rollup_fields() {
        let sample = "\
00400000-7fff00000000 ---p 00000000 00:00 0 [rollup]
Rss:             4150596 kB
Pss:             4084368 kB
Shared_Clean:      76940 kB
Shared_Dirty:          0 kB
Private_Clean:     21660 kB
Private_Dirty:   4051996 kB
Referenced:      2150148 kB
Anonymous:       4053776 kB
Swap:             260124 kB
SwapPss:          260124 kB
";
        let r = parse_smaps_rollup(sample);
        assert_eq!(r.rss_kb, 4_150_596);
        assert_eq!(r.pss_kb, 4_084_368);
        assert_eq!(r.shared_clean_kb, 76_940);
        assert_eq!(r.private_dirty_kb, 4_051_996);
        assert_eq!(r.swap_pss_kb, 260_124);
    }

    #[test]
    fn convex_hull_data_size_matches_physx_formula() {
        // 8 verts, 6 polys, 12 edges (no edge8 flag), 24 indices:
        // 6*20 + 8*15 + 24 + 12*2 = 120 + 120 + 24 + 24 = 288
        assert_eq!(convex_hull_data_size(8, 6, 12, 24), 288);
        // Same with bit 15 (edge8 flag) + unaligned indices (25):
        // 288 + 1 + 12*4 = 337 -> rounded up to 4 = 340
        assert_eq!(convex_hull_data_size(8, 6, 0x8000 | 12, 25), 340);
    }

    #[test]
    fn relocate_dt_tile_pointers_updates_all_interior_fields_and_clears_free_flag() {
        let mut tile = [0u8; DT_MESH_TILE_SIZE];
        let base = tile.as_mut_ptr() as usize;
        let old_data: usize = 0x1000_0000;
        let new_data: usize = 0x7000_0000;
        let data_size: usize = 4096;
        // Set interior pointers at known byte offsets inside old_data, with bvTree (+0x40) = NULL.
        let test_offs: [(usize, usize); 12] = [
            (0x08, old_data),
            (0x10, old_data + 0x74),
            (0x18, old_data + 0x120),
            (0x20, old_data + 0x300),
            (0x28, old_data + 0x500),
            (0x30, old_data + 0x600),
            (0x38, old_data + 0x700),
            (0x40, 0), // bvTree = NULL must stay NULL
            (0x48, old_data + 0x800),
            (0x50, old_data + 0x900),
            (0x70, old_data + 0xa00),
            (0x78, old_data + data_size), // end-of-buffer empty sub-slice must relocate too
        ];
        unsafe {
            for (off, val) in test_offs {
                *((base + off) as *mut usize) = val;
            }
            *((base + DT_TILE_DATA_OFF) as *mut usize) = old_data;
            *((base + DT_TILE_DATA_SIZE_OFF) as *mut i32) = data_size as i32;
            *((base + DT_TILE_FLAGS_OFF) as *mut i32) = 0x05; // DT_TILE_FREE_DATA | bit 2
            relocate_dt_tile_pointers(base, old_data, data_size, new_data);
            assert_eq!(*((base + DT_TILE_DATA_OFF) as *const usize), new_data);
            assert_eq!(*((base + DT_TILE_FLAGS_OFF) as *const i32), 0x04);
            assert_eq!(*((base + 0x08) as *const usize), new_data);
            assert_eq!(*((base + 0x10) as *const usize), new_data + 0x74);
            assert_eq!(*((base + 0x40) as *const usize), 0);
            assert_eq!(*((base + 0x78) as *const usize), new_data + data_size);
        }
    }
