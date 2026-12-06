//! Finding call sites in machine code, shared by the DLL and the offline checks
//! (`examples/benchcheck.rs` includes this file).

/// A `call rel32` that follows `lea rcx,[rip+list]` within a few bytes: an add to a global array.
#[derive(Debug, PartialEq)]
pub struct Add {
    /// Offset of the call's E8 byte in the scanned code.
    pub at: usize,
    pub target: usize,
}

/// Every add to the list in `code` (loaded at `base`), in order.
pub fn adds_to(code: &[u8], base: usize, list: usize) -> Vec<Add> {
    let rel = |i: usize| i32::from_le_bytes(code[i..i + 4].try_into().unwrap()) as isize;
    let mut out = vec![];
    for i in 0..code.len().saturating_sub(7) {
        if code[i..i + 3] != [0x48, 0x8d, 0x0d] || (base + i + 7).wrapping_add_signed(rel(i + 3)) != list {
            continue;
        }
        // Only argument setup in between: `mov rdx,r14` and the like.
        if let Some(c) = (i + 7..(i + 7 + 8).min(code.len().saturating_sub(4))).find(|&c| code[c] == 0xe8) {
            out.push(Add { at: c, target: (base + c + 5).wrapping_add_signed(rel(c + 1)) });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_calls_after_loading_the_list() {
        // lea rcx,[rip+X]; mov rdx,r14; call +0x100 / lea rcx,[rip+other]; call / lea rcx,[rip+X]; call
        let base = 0x1000;
        let mut code = vec![];
        let lea = |code: &mut Vec<u8>, to: usize| {
            let end = base + code.len() + 7;
            code.extend([0x48, 0x8d, 0x0d]);
            code.extend(((to as isize - end as isize) as i32).to_le_bytes());
        };
        let call = |code: &mut Vec<u8>, to: usize| {
            let end = base + code.len() + 5;
            code.push(0xe8);
            code.extend(((to as isize - end as isize) as i32).to_le_bytes());
        };
        lea(&mut code, 0x9000);
        code.extend([0x49, 0x8b, 0xd6]);
        call(&mut code, 0x5000);
        lea(&mut code, 0x9100);
        call(&mut code, 0x6000);
        lea(&mut code, 0x9000);
        call(&mut code, 0x7000);
        code.extend([0xcc; 8]);
        let adds = adds_to(&code, base, 0x9000);
        assert_eq!(adds, vec![Add { at: 10, target: 0x5000 }, Add { at: 34, target: 0x7000 }]);
    }
}
