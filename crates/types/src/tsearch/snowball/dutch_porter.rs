//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_dutch_porter.c`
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
    pub i_p2: i32,
    pub i_p1: i32,
    pub b_e_found: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [97];
static S_1: [u8; 1] = [101];
static S_2: [u8; 1] = [105];
static S_3: [u8; 1] = [111];
static S_4: [u8; 1] = [117];
static S_5: [u8; 1] = [89];
static S_6: [u8; 1] = [73];
static S_7: [u8; 1] = [89];
static S_8: [u8; 1] = [121];
static S_9: [u8; 1] = [105];
static S_10: [u8; 3] = [103, 101, 109];
static S_11: [u8; 4] = [104, 101, 105, 100];
static S_12: [u8; 4] = [104, 101, 105, 100];
static S_13: [u8; 2] = [101, 110];
static S_14: [u8; 2] = [105, 103];
static S_0_1: [u8; 2] = [195, 161];
static S_0_2: [u8; 2] = [195, 164];
static S_0_3: [u8; 2] = [195, 169];
static S_0_4: [u8; 2] = [195, 171];
static S_0_5: [u8; 2] = [195, 173];
static S_0_6: [u8; 2] = [195, 175];
static S_0_7: [u8; 2] = [195, 179];
static S_0_8: [u8; 2] = [195, 182];
static S_0_9: [u8; 2] = [195, 186];
static S_0_10: [u8; 2] = [195, 188];
static S_1_1: [u8; 1] = [73];
static S_1_2: [u8; 1] = [89];
static S_2_0: [u8; 2] = [100, 100];
static S_2_1: [u8; 2] = [107, 107];
static S_2_2: [u8; 2] = [116, 116];
static S_3_0: [u8; 3] = [101, 110, 101];
static S_3_1: [u8; 2] = [115, 101];
static S_3_2: [u8; 2] = [101, 110];
static S_3_3: [u8; 5] = [104, 101, 100, 101, 110];
static S_3_4: [u8; 1] = [115];
static S_4_0: [u8; 3] = [101, 110, 100];
static S_4_1: [u8; 2] = [105, 103];
static S_4_2: [u8; 3] = [105, 110, 103];
static S_4_3: [u8; 4] = [108, 105, 106, 107];
static S_4_4: [u8; 4] = [98, 97, 97, 114];
static S_4_5: [u8; 3] = [98, 97, 114];
static S_5_0: [u8; 2] = [97, 97];
static S_5_1: [u8; 2] = [101, 101];
static S_5_2: [u8; 2] = [111, 111];
static S_5_3: [u8; 2] = [117, 117];
static G_V: [u8; 17] = [17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static G_V_I: [u8; 20] = [
    1, 0, 0, 17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128,
];
static G_V_J: [u8; 17] = [17, 67, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static A_0: [Among; 11] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -5,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: -7,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: -8,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: -9,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: -10,
        result: 5,
        function: 0,
    },
];
static A_1: [Among; 3] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 3] = [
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
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_3: [Among; 5] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 2,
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
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_4: [Among; 6] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: 0,
        result: 5,
        function: 0,
    },
];
static A_5: [Among; 4] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            z.bra = z.c;
            if ((((z.c + 1) >= z.l) || (((z.p[(z.c + 1) as usize] as i32) >> 5) != 5))
                || !(((340306450 >> ((z.p[(z.c + 1) as usize] as i32) & 31)) & 1) != 0))
            {
                among_var = 6;
            } else {
                among_var = find_among(z, &A_0, None);
            }
            z.ket = z.c;
            'lab0: {
                'l2: {
                    match among_var {
                        1 => {
                            {
                                ret = slice_from_s(z, 1, &S_0);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        2 => {
                            {
                                ret = slice_from_s(z, 1, &S_1);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        3 => {
                            {
                                ret = slice_from_s(z, 1, &S_2);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        4 => {
                            {
                                ret = slice_from_s(z, 1, &S_3);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        5 => {
                            {
                                ret = slice_from_s(z, 1, &S_4);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        6 => {
                            {
                                ret = skip_utf8(&z.p, z.c, z.l, 1);
                                if (ret < 0) {
                                    break 'lab0;
                                }
                                z.c = ret;
                            }
                            break 'l2;
                        }
                        _ => {}
                    }
                }
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    {
        v_3 = z.c;
        z.bra = z.c;
        'lab1: {
            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                z.c = v_3;
                break 'lab1;
            }
            z.c += 1;
            z.ket = z.c;
            {
                ret = slice_from_s(z, 1, &S_5);
                if (ret < 0) {
                    return ret;
                }
            }
        }
    }
    'l3: loop {
        v_4 = z.c;
        'lab2: {
            {
                ret = out_grouping_u(z, &G_V, 97, 232, 1);
                if (ret < 0) {
                    break 'lab2;
                }
                z.c += ret;
            }
            {
                v_5 = z.c;
                z.bra = z.c;
                'lab3: {
                    'l4: loop {
                        v_6 = z.c;
                        'lab4: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 105)) {
                                break 'lab4;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            {
                                v_7 = z.c;
                                'lab5: {
                                    if (in_grouping_u(z, &G_V, 97, 232, 0) != 0) {
                                        break 'lab5;
                                    }
                                    {
                                        ret = slice_from_s(z, 1, &S_6);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                }
                                z.c = v_7;
                            }
                            break 'l4;
                        }
                        z.c = v_6;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                            z.c = v_5;
                            break 'lab3;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        {
                            ret = slice_from_s(z, 1, &S_7);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l4;
                    }
                }
            }
            continue 'l3;
        }
        z.c = v_4;
        break 'l3;
    }
    return 1;
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut i_x: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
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
        ret = out_grouping_u(z, &G_V, 97, 232, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 232, 1);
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
    {
        ret = out_grouping_u(z, &G_V, 97, 232, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 232, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p2 = z.c;
    return 1;
}

fn r_postlude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        z.bra = z.c;
        if ((z.c >= z.l)
            || (((z.p[(z.c + 0) as usize] as i32) != 73)
                && ((z.p[(z.c + 0) as usize] as i32) != 89)))
        {
            among_var = 3;
        } else {
            among_var = find_among(z, &A_1, None);
        }
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_8);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_9);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab0;
                            }
                            z.c = ret;
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
    }
    return 1;
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_undouble(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        v_1 = (z.l - z.c);
        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1050640 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            return 0;
        }
        if !(find_among_b(z, &A_2, None) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
    }
    z.ket = z.c;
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

fn r_e_ending(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.b_e_found = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
        return 0;
    }
    z.c -= 1;
    z.bra = z.c;
    {
        ret = r_R1(z);
        if (ret <= 0) {
            return ret;
        }
    }
    {
        v_1 = (z.l - z.c);
        if (out_grouping_b_u(z, &G_V, 97, 232, 0) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.x.b_e_found = 1;
    return r_undouble(z);
}

fn r_en_ending(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        ret = r_R1(z);
        if (ret <= 0) {
            return ret;
        }
    }
    {
        v_1 = (z.l - z.c);
        if (out_grouping_b_u(z, &G_V, 97, 232, 0) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
        {
            v_2 = (z.l - z.c);
            'lab0: {
                if !(eq_s_b(z, 3, &S_10) != 0) {
                    break 'lab0;
                }
                return 0;
            }
            z.c = (z.l - v_2);
        }
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return r_undouble(z);
}

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((540704 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab0;
            }
            among_var = find_among_b(z, &A_3, None);
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            'l1: {
                match among_var {
                    1 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 4, &S_11);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    2 => {
                        {
                            ret = r_en_ending(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    3 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        if (out_grouping_b_u(z, &G_V_J, 97, 232, 0) != 0) {
                            break 'lab0;
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_1);
    }
    {
        v_2 = (z.l - z.c);
        {
            ret = r_e_ending(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        z.ket = z.c;
        'lab1: {
            if !(eq_s_b(z, 4, &S_12) != 0) {
                break 'lab1;
            }
            z.bra = z.c;
            {
                ret = r_R2(z);
                if (ret == 0) {
                    break 'lab1;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            {
                v_4 = (z.l - z.c);
                'lab2: {
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 99)) {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'lab1;
                }
                z.c = (z.l - v_4);
            }
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.ket = z.c;
            if !(eq_s_b(z, 2, &S_13) != 0) {
                break 'lab1;
            }
            z.bra = z.c;
            {
                ret = r_en_ending(z);
                if (ret == 0) {
                    break 'lab1;
                }
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_5 = (z.l - z.c);
        z.ket = z.c;
        'lab3: {
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((264336 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab3;
            }
            among_var = find_among_b(z, &A_4, None);
            if !(among_var != 0) {
                break 'lab3;
            }
            z.bra = z.c;
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        'l3: loop {
                            v_6 = (z.l - z.c);
                            z.ket = z.c;
                            'lab4: {
                                if !(eq_s_b(z, 2, &S_14) != 0) {
                                    break 'lab4;
                                }
                                z.bra = z.c;
                                {
                                    ret = r_R2(z);
                                    if (ret == 0) {
                                        break 'lab4;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                {
                                    v_7 = (z.l - z.c);
                                    'lab5: {
                                        if ((z.c <= z.lb)
                                            || ((z.p[(z.c - 1) as usize] as i32) != 101))
                                        {
                                            break 'lab5;
                                        }
                                        z.c -= 1;
                                        break 'lab4;
                                    }
                                    z.c = (z.l - v_7);
                                }
                                {
                                    ret = slice_del(z);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l3;
                            }
                            z.c = (z.l - v_6);
                            {
                                ret = r_undouble(z);
                                if (ret == 0) {
                                    break 'lab3;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_8 = (z.l - z.c);
                            'lab6: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                                    break 'lab6;
                                }
                                z.c -= 1;
                                break 'lab3;
                            }
                            z.c = (z.l - v_8);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_e_ending(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    4 => {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        if !(z.x.b_e_found != 0) {
                            break 'lab3;
                        }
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
        }
        z.c = (z.l - v_5);
    }
    {
        v_9 = (z.l - z.c);
        'lab7: {
            if (out_grouping_b_u(z, &G_V_I, 73, 232, 0) != 0) {
                break 'lab7;
            }
            {
                v_10 = (z.l - z.c);
                if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                    || !(((2129954 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                {
                    break 'lab7;
                }
                if !(find_among_b(z, &A_5, None) != 0) {
                    break 'lab7;
                }
                if (out_grouping_b_u(z, &G_V, 97, 232, 0) != 0) {
                    break 'lab7;
                }
                z.c = (z.l - v_10);
            }
            z.ket = z.c;
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    break 'lab7;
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
        }
        z.c = (z.l - v_9);
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        v_1 = z.c;
        {
            ret = r_prelude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        {
            ret = r_mark_regions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        ret = r_standard_suffix(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    {
        v_3 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_3;
    }
    return 1;
}
