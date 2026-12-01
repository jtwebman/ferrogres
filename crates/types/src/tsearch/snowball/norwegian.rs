//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_norwegian.c`
//! by `crates/types/tools/snowball_gen.py`; do not edit.
#![allow(
    non_upper_case_globals,
    non_snake_case,
    unused_mut,
    unused_variables,
    unused_assignments,
    unused_labels,
    unused_parens,
    unreachable_code,
    dead_code,
    clippy::all
)]

use super::*;

#[derive(Default)]
pub struct Local {
    pub i_p1: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [101, 114];
static S_0_1: [u8; 3] = [105, 110, 100];
static S_0_2: [u8; 2] = [107, 107];
static S_0_3: [u8; 2] = [110, 107];
static S_0_4: [u8; 3] = [97, 109, 109];
static S_0_5: [u8; 3] = [111, 109, 109];
static S_0_6: [u8; 3] = [107, 97, 112];
static S_0_7: [u8; 4] = [115, 107, 97, 112];
static S_0_8: [u8; 2] = [112, 112];
static S_0_9: [u8; 2] = [108, 116];
static S_0_10: [u8; 3] = [97, 115, 116];
static S_0_11: [u8; 4] = [195, 184, 115, 116];
static S_0_12: [u8; 1] = [118];
static S_0_13: [u8; 3] = [104, 97, 118];
static S_0_14: [u8; 3] = [103, 105, 118];
static S_1_0: [u8; 1] = [97];
static S_1_1: [u8; 1] = [101];
static S_1_2: [u8; 3] = [101, 100, 101];
static S_1_3: [u8; 4] = [97, 110, 100, 101];
static S_1_4: [u8; 4] = [101, 110, 100, 101];
static S_1_5: [u8; 3] = [97, 110, 101];
static S_1_6: [u8; 3] = [101, 110, 101];
static S_1_7: [u8; 6] = [104, 101, 116, 101, 110, 101];
static S_1_8: [u8; 4] = [101, 114, 116, 101];
static S_1_9: [u8; 2] = [101, 110];
static S_1_10: [u8; 5] = [104, 101, 116, 101, 110];
static S_1_11: [u8; 2] = [97, 114];
static S_1_12: [u8; 2] = [101, 114];
static S_1_13: [u8; 5] = [104, 101, 116, 101, 114];
static S_1_14: [u8; 1] = [115];
static S_1_15: [u8; 2] = [97, 115];
static S_1_16: [u8; 2] = [101, 115];
static S_1_17: [u8; 4] = [101, 100, 101, 115];
static S_1_18: [u8; 5] = [101, 110, 100, 101, 115];
static S_1_19: [u8; 4] = [101, 110, 101, 115];
static S_1_20: [u8; 7] = [104, 101, 116, 101, 110, 101, 115];
static S_1_21: [u8; 3] = [101, 110, 115];
static S_1_22: [u8; 6] = [104, 101, 116, 101, 110, 115];
static S_1_23: [u8; 3] = [101, 114, 115];
static S_1_24: [u8; 3] = [101, 116, 115];
static S_1_25: [u8; 2] = [101, 116];
static S_1_26: [u8; 3] = [104, 101, 116];
static S_1_27: [u8; 3] = [101, 114, 116];
static S_1_28: [u8; 3] = [97, 115, 116];
static S_2_0: [u8; 2] = [100, 116];
static S_2_1: [u8; 2] = [118, 116];
static S_3_0: [u8; 3] = [108, 101, 103];
static S_3_1: [u8; 4] = [101, 108, 101, 103];
static S_3_2: [u8; 2] = [105, 103];
static S_3_3: [u8; 3] = [101, 105, 103];
static S_3_4: [u8; 3] = [108, 105, 103];
static S_3_5: [u8; 4] = [101, 108, 105, 103];
static S_3_6: [u8; 3] = [101, 108, 115];
static S_3_7: [u8; 3] = [108, 111, 118];
static S_3_8: [u8; 4] = [101, 108, 111, 118];
static S_3_9: [u8; 4] = [115, 108, 111, 118];
static S_3_10: [u8; 7] = [104, 101, 116, 115, 108, 111, 118];
static G_V: [u8; 19] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 2, 142,
];
static G_S_ENDING: [u8; 4] = [119, 125, 148, 1];
static A_0: [Among; 15] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: -8,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: -10,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: -11,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: -12,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: -2,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 29] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: -7,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_13,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_20,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_21,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_23,
        substring_i: -9,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_24,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_27,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 2] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_3: [Among; 11] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut i_x: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_p1 = z.l;
    {
        v_1 = z.c;
        {
            ret = skip_utf8(&z.p, z.c, z.l, 3);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        i_x = z.c;
        z.c = v_1;
    }
    {
        ret = out_grouping_u(z, &G_V, 97, 248, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 248, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p1 = z.c;
    'lab0: {
        if (z.x.i_p1 >= i_x) {
            break 'lab0;
        }
        z.x.i_p1 = i_x;
    }
    return 1;
}

fn r_main_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1851426 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_1, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                    || !(((5318672 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                {
                    among_var = 1;
                } else {
                    among_var = find_among_b(z, &A_0, None);
                }
                'l2: {
                    match among_var {
                        1 => {
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        _ => {}
                    }
                }
                break 'l1;
            }
            3 => {
                'l3: loop {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if (in_grouping_b_u(z, &G_S_ENDING, 98, 122, 0) != 0) {
                            break 'lab0;
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_2);
                    'lab1: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 114)) {
                            break 'lab1;
                        }
                        z.c -= 1;
                        {
                            v_3 = (z.l - z.c);
                            'lab2: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                                    break 'lab2;
                                }
                                z.c -= 1;
                                break 'lab1;
                            }
                            z.c = (z.l - v_3);
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_2);
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 107)) {
                        return 0;
                    }
                    z.c -= 1;
                    if (out_grouping_b_u(z, &G_V, 97, 248, 0) != 0) {
                        return 0;
                    }
                    break 'l3;
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 2, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_consonant_pair(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        {
            if (z.c < z.x.i_p1) {
                return 0;
            }
            v_2 = z.lb;
            z.lb = z.x.i_p1;
            z.ket = z.c;
            if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
                z.lb = v_2;
                return 0;
            }
            if !(find_among_b(z, &A_2, None) != 0) {
                z.lb = v_2;
                return 0;
            }
            z.bra = z.c;
            z.lb = v_2;
        }
        z.c = (z.l - v_1);
    }
    {
        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
        if (ret < 0) {
            return 0;
        }
        z.c = ret;
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_other_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((4718720 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        if !(find_among_b(z, &A_3, None) != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    {
        v_1 = z.c;
        {
            ret = r_mark_regions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        {
            ret = r_main_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_consonant_pair(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_other_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    z.c = z.lb;
    return 1;
}
