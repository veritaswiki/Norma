use std::cmp::Ordering;

use crate::types::CoreError;

pub const DECISION2_MIN_OPTIONS: usize = 2;
pub const DECISION2_MAX_OPTIONS: usize = 255;
pub const DECISION2_MAX_BATCH_QUESTIONS: usize = 1024;
pub const Q16_ONE: u32 = 65_536;

const EXP_CLAMP_NEG_MILLI: i32 = -12_000;
const INV_LN2_SCALE_1E6: u64 = 94_548_463;
const LN2_Q24: u128 = 11_629_080;
const Q24_ONE: u128 = 16_777_216;

const NEG_P_LN_P_Q16: [u16; 1001] = [
    0, 453, 815, 1142, 1447, 1736, 2012, 2276, 2531, 2778, 3018, 3251, 3478, 3700, 3917, 4128,
    4336, 4539, 4739, 4935, 5128, 5317, 5503, 5686, 5866, 6044, 6219, 6391, 6561, 6729, 6894, 7057,
    7218, 7377, 7535, 7690, 7843, 7994, 8144, 8292, 8438, 8583, 8726, 8867, 9007, 9145, 9282, 9418,
    9552, 9685, 9816, 9947, 10075, 10203, 10329, 10455, 10578, 10701, 10823, 10943, 11063, 11181,
    11298, 11414, 11530, 11644, 11757, 11869, 11980, 12090, 12199, 12308, 12415, 12521, 12627,
    12732, 12835, 12938, 13040, 13142, 13242, 13342, 13440, 13538, 13636, 13732, 13828, 13923,
    14017, 14110, 14203, 14295, 14386, 14476, 14566, 14655, 14743, 14831, 14918, 15005, 15090,
    15175, 15260, 15343, 15427, 15509, 15591, 15672, 15753, 15833, 15912, 15991, 16069, 16147,
    16224, 16300, 16376, 16452, 16526, 16601, 16674, 16748, 16820, 16892, 16964, 17035, 17105,
    17175, 17245, 17314, 17382, 17450, 17517, 17584, 17651, 17717, 17782, 17847, 17912, 17976,
    18039, 18102, 18165, 18227, 18289, 18350, 18411, 18471, 18531, 18590, 18649, 18708, 18766,
    18824, 18881, 18938, 18994, 19050, 19106, 19161, 19216, 19270, 19324, 19378, 19431, 19484,
    19536, 19588, 19640, 19691, 19742, 19792, 19842, 19892, 19941, 19990, 20038, 20086, 20134,
    20182, 20229, 20275, 20322, 20367, 20413, 20458, 20503, 20548, 20592, 20636, 20679, 20722,
    20765, 20808, 20850, 20891, 20933, 20974, 21015, 21055, 21095, 21135, 21174, 21214, 21252,
    21291, 21329, 21367, 21404, 21442, 21479, 21515, 21551, 21587, 21623, 21658, 21693, 21728,
    21763, 21797, 21831, 21864, 21897, 21930, 21963, 21995, 22027, 22059, 22091, 22122, 22153,
    22183, 22214, 22244, 22274, 22303, 22332, 22361, 22390, 22418, 22447, 22474, 22502, 22529,
    22556, 22583, 22610, 22636, 22662, 22688, 22713, 22738, 22763, 22788, 22812, 22836, 22860,
    22884, 22907, 22930, 22953, 22976, 22998, 23020, 23042, 23064, 23085, 23106, 23127, 23148,
    23168, 23188, 23208, 23228, 23247, 23267, 23286, 23304, 23323, 23341, 23359, 23377, 23394,
    23412, 23429, 23446, 23462, 23479, 23495, 23511, 23526, 23542, 23557, 23572, 23587, 23601,
    23616, 23630, 23644, 23658, 23671, 23684, 23697, 23710, 23723, 23735, 23747, 23759, 23771,
    23783, 23794, 23805, 23816, 23827, 23837, 23847, 23857, 23867, 23877, 23886, 23896, 23905,
    23914, 23922, 23931, 23939, 23947, 23955, 23962, 23970, 23977, 23984, 23991, 23997, 24004,
    24010, 24016, 24022, 24028, 24033, 24038, 24043, 24048, 24053, 24057, 24062, 24066, 24070,
    24073, 24077, 24080, 24084, 24087, 24089, 24092, 24094, 24097, 24099, 24101, 24102, 24104,
    24105, 24106, 24107, 24108, 24109, 24109, 24109, 24109, 24109, 24109, 24108, 24108, 24107,
    24106, 24105, 24104, 24102, 24100, 24098, 24096, 24094, 24092, 24089, 24087, 24084, 24081,
    24077, 24074, 24070, 24067, 24063, 24059, 24054, 24050, 24045, 24041, 24036, 24031, 24025,
    24020, 24014, 24009, 24003, 23997, 23991, 23984, 23978, 23971, 23964, 23957, 23950, 23942,
    23935, 23927, 23920, 23912, 23903, 23895, 23887, 23878, 23869, 23860, 23851, 23842, 23833,
    23823, 23813, 23804, 23794, 23783, 23773, 23763, 23752, 23741, 23730, 23719, 23708, 23697,
    23685, 23674, 23662, 23650, 23638, 23626, 23613, 23601, 23588, 23575, 23562, 23549, 23536,
    23522, 23509, 23495, 23481, 23467, 23453, 23439, 23424, 23410, 23395, 23380, 23365, 23350,
    23335, 23319, 23304, 23288, 23272, 23256, 23240, 23224, 23207, 23191, 23174, 23157, 23140,
    23123, 23106, 23089, 23071, 23054, 23036, 23018, 23000, 22982, 22963, 22945, 22926, 22908,
    22889, 22870, 22851, 22831, 22812, 22792, 22773, 22753, 22733, 22713, 22693, 22673, 22652,
    22632, 22611, 22590, 22569, 22548, 22527, 22505, 22484, 22462, 22441, 22419, 22397, 22375,
    22352, 22330, 22308, 22285, 22262, 22239, 22216, 22193, 22170, 22147, 22123, 22100, 22076,
    22052, 22028, 22004, 21980, 21955, 21931, 21906, 21881, 21857, 21832, 21806, 21781, 21756,
    21730, 21705, 21679, 21653, 21627, 21601, 21575, 21549, 21522, 21496, 21469, 21443, 21416,
    21389, 21362, 21334, 21307, 21279, 21252, 21224, 21196, 21168, 21140, 21112, 21084, 21055,
    21027, 20998, 20969, 20941, 20912, 20883, 20853, 20824, 20795, 20765, 20735, 20706, 20676,
    20646, 20616, 20585, 20555, 20525, 20494, 20463, 20432, 20402, 20371, 20339, 20308, 20277,
    20245, 20214, 20182, 20150, 20118, 20086, 20054, 20022, 19990, 19957, 19925, 19892, 19859,
    19827, 19794, 19760, 19727, 19694, 19661, 19627, 19593, 19560, 19526, 19492, 19458, 19424,
    19389, 19355, 19321, 19286, 19251, 19217, 19182, 19147, 19112, 19076, 19041, 19006, 18970,
    18935, 18899, 18863, 18827, 18791, 18755, 18719, 18682, 18646, 18609, 18573, 18536, 18499,
    18462, 18425, 18388, 18351, 18313, 18276, 18238, 18201, 18163, 18125, 18087, 18049, 18011,
    17973, 17934, 17896, 17857, 17819, 17780, 17741, 17702, 17663, 17624, 17585, 17545, 17506,
    17466, 17427, 17387, 17347, 17307, 17267, 17227, 17187, 17147, 17106, 17066, 17025, 16984,
    16944, 16903, 16862, 16821, 16779, 16738, 16697, 16655, 16614, 16572, 16530, 16489, 16447,
    16405, 16363, 16320, 16278, 16236, 16193, 16151, 16108, 16065, 16022, 15979, 15936, 15893,
    15850, 15807, 15763, 15720, 15676, 15632, 15589, 15545, 15501, 15457, 15413, 15368, 15324,
    15280, 15235, 15190, 15146, 15101, 15056, 15011, 14966, 14921, 14876, 14830, 14785, 14740,
    14694, 14648, 14603, 14557, 14511, 14465, 14419, 14372, 14326, 14280, 14233, 14187, 14140,
    14093, 14047, 14000, 13953, 13906, 13858, 13811, 13764, 13716, 13669, 13621, 13574, 13526,
    13478, 13430, 13382, 13334, 13286, 13238, 13189, 13141, 13092, 13044, 12995, 12946, 12897,
    12848, 12799, 12750, 12701, 12652, 12602, 12553, 12503, 12454, 12404, 12354, 12304, 12254,
    12204, 12154, 12104, 12054, 12003, 11953, 11902, 11852, 11801, 11750, 11699, 11648, 11597,
    11546, 11495, 11444, 11392, 11341, 11289, 11238, 11186, 11134, 11082, 11030, 10978, 10926,
    10874, 10822, 10770, 10717, 10665, 10612, 10559, 10507, 10454, 10401, 10348, 10295, 10242,
    10189, 10135, 10082, 10029, 9975, 9921, 9868, 9814, 9760, 9706, 9652, 9598, 9544, 9490, 9436,
    9381, 9327, 9272, 9218, 9163, 9108, 9053, 8998, 8943, 8888, 8833, 8778, 8723, 8667, 8612, 8556,
    8501, 8445, 8389, 8333, 8277, 8221, 8165, 8109, 8053, 7997, 7940, 7884, 7827, 7771, 7714, 7657,
    7600, 7544, 7487, 7429, 7372, 7315, 7258, 7201, 7143, 7086, 7028, 6970, 6913, 6855, 6797, 6739,
    6681, 6623, 6565, 6507, 6448, 6390, 6332, 6273, 6214, 6156, 6097, 6038, 5979, 5920, 5861, 5802,
    5743, 5684, 5624, 5565, 5506, 5446, 5386, 5327, 5267, 5207, 5147, 5087, 5027, 4967, 4907, 4847,
    4786, 4726, 4666, 4605, 4544, 4484, 4423, 4362, 4301, 4240, 4179, 4118, 4057, 3996, 3935, 3873,
    3812, 3750, 3689, 3627, 3565, 3503, 3442, 3380, 3318, 3256, 3193, 3131, 3069, 3007, 2944, 2882,
    2819, 2757, 2694, 2631, 2568, 2505, 2442, 2379, 2316, 2253, 2190, 2127, 2063, 2000, 1936, 1873,
    1809, 1745, 1682, 1618, 1554, 1490, 1426, 1362, 1298, 1233, 1169, 1105, 1040, 976, 911, 846,
    782, 717, 652, 587, 522, 457, 392, 327, 262, 196, 131, 66, 0,
];

const LN_K_Q16: [u32; 256] = [
    0, 0, 45426, 71999, 90852, 105476, 117425, 127527, 136278, 143997, 150902, 157148, 162851,
    168097, 172953, 177475, 181704, 185677, 189423, 192967, 196328, 199526, 202575, 205488, 208277,
    210952, 213523, 215996, 218379, 220679, 222901, 225050, 227130, 229147, 231104, 233003, 234849,
    236645, 238393, 240095, 241754, 243373, 244952, 246494, 248001, 249473, 250914, 252323, 253703,
    255054, 256378, 257676, 258949, 260197, 261422, 262625, 263805, 264965, 266105, 267225, 268327,
    269410, 270476, 271524, 272557, 273573, 274573, 275559, 276530, 277486, 278429, 279359, 280276,
    281180, 282071, 282951, 283819, 284676, 285521, 286356, 287180, 287995, 288799, 289593, 290378,
    291154, 291920, 292678, 293427, 294167, 294900, 295624, 296340, 297048, 297749, 298443, 299129,
    299808, 300480, 301146, 301804, 302457, 303102, 303742, 304375, 305002, 305623, 306239, 306848,
    307452, 308051, 308644, 309232, 309814, 310392, 310964, 311531, 312094, 312652, 313205, 313753,
    314297, 314836, 315371, 315902, 316428, 316951, 317469, 317983, 318493, 318999, 319501, 319999,
    320494, 320985, 321472, 321956, 322436, 322912, 323386, 323855, 324322, 324785, 325245, 325702,
    326155, 326606, 327053, 327497, 327939, 328377, 328812, 329245, 329675, 330102, 330526, 330947,
    331366, 331782, 332196, 332607, 333015, 333421, 333824, 334225, 334623, 335019, 335413, 335804,
    336193, 336580, 336964, 337346, 337726, 338104, 338479, 338853, 339224, 339593, 339961, 340326,
    340689, 341050, 341409, 341766, 342121, 342475, 342826, 343175, 343523, 343869, 344213, 344555,
    344896, 345234, 345571, 345907, 346240, 346572, 346902, 347231, 347557, 347883, 348206, 348528,
    348849, 349168, 349485, 349801, 350115, 350428, 350739, 351049, 351358, 351665, 351970, 352274,
    352577, 352878, 353178, 353477, 353774, 354070, 354364, 354658, 354950, 355240, 355530, 355818,
    356104, 356390, 356674, 356957, 357239, 357520, 357799, 358078, 358355, 358631, 358906, 359179,
    359452, 359723, 359993, 360262, 360530, 360797, 361063, 361328, 361592, 361854, 362116, 362377,
    362636, 362895, 363152,
];

#[must_use]
pub const fn isqrt_u128(n: u128) -> u128 {
    n.isqrt()
}

#[must_use]
pub const fn exp_q16(delta_milli: i32) -> u32 {
    if delta_milli >= 0 {
        return Q16_ONE;
    }
    if delta_milli <= EXP_CLAMP_NEG_MILLI {
        return 0;
    }
    let u = (-delta_milli) as u64;
    let u_bits_q16 = (u * INV_LN2_SCALE_1E6) / 1_000_000;
    let int_shift = (u_bits_q16 >> 16) as u32;
    if int_shift >= 17 {
        return 0;
    }
    let frac_q16 = (u_bits_q16 & 0xFFFF) as u128;
    let t = (frac_q16 * LN2_Q24) >> 16;
    let mut acc = Q24_ONE - (t * Q24_ONE) / (7 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / (6 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / (5 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / (4 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / (3 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / (2 * Q24_ONE);
    acc = Q24_ONE - (t * acc) / Q24_ONE;
    ((acc >> 8) >> int_shift) as u32
}

#[must_use]
pub fn sigmoid_milli(logit_milli: i32) -> u16 {
    if logit_milli == 0 {
        return 500;
    }
    if logit_milli < 0 {
        let neg = logit_milli.saturating_neg();
        return 1_000u16.saturating_sub(sigmoid_milli(neg));
    }
    let e = u64::from(exp_q16(-logit_milli));
    let denom = u64::from(Q16_ONE) + e;
    let num = u64::from(Q16_ONE) * 1_000 + denom / 2;
    (num / denom).clamp(500, 1_000) as u16
}

pub fn softmax_milli_into(logits_milli: &[i32], out: &mut Vec<u16>) -> Result<(), CoreError> {
    let k = logits_milli.len();
    if !(DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS).contains(&k) {
        return Err(CoreError::InvalidInput(format!(
            "decision option count {k} outside allowed {DECISION2_MIN_OPTIONS}..={DECISION2_MAX_OPTIONS}"
        )));
    }
    let max_logit = logits_milli.iter().copied().max().unwrap_or(0);
    let mut weights = Vec::with_capacity(k);
    let mut total_w = 0u64;
    for &logit in logits_milli {
        let w = u64::from(exp_q16(logit.saturating_sub(max_logit)));
        total_w = total_w.saturating_add(w);
        weights.push(w);
    }
    if total_w == 0 {
        return Err(CoreError::InvalidInput(
            "softmax weight sum underflowed".into(),
        ));
    }
    out.clear();
    out.reserve(k);
    let mut remainders: Vec<(usize, u64, u64)> = Vec::with_capacity(k);
    let mut floor_sum = 0u16;
    for (idx, &w) in weights.iter().enumerate() {
        let scaled = w.saturating_mul(1_000);
        let floor_val = (scaled / total_w) as u16;
        let rem = scaled % total_w;
        floor_sum = floor_sum.saturating_add(floor_val);
        out.push(floor_val);
        remainders.push((idx, rem, w));
    }
    let needed = usize::from(1_000u16.saturating_sub(floor_sum));
    if needed > 0 {
        remainders.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        for &(idx, _, _) in remainders.iter().take(needed) {
            if let Some(slot) = out.get_mut(idx) {
                *slot = slot.saturating_add(1);
            }
        }
    }
    Ok(())
}

pub fn softmax_stack_into<const K: usize>(logits_milli: &[i32; K]) -> [u16; K] {
    let mut out = [0u16; K];
    if K == 0 {
        return out;
    }
    if K == 1 {
        if let Some(first) = out.get_mut(0) {
            *first = 1_000;
        }
        return out;
    }
    let mut max_logit = i32::MIN;
    for &l in logits_milli {
        if l > max_logit {
            max_logit = l;
        }
    }
    let mut weights = [0u64; K];
    let mut total_w = 0u64;
    for (idx, &logit) in logits_milli.iter().enumerate() {
        let w = u64::from(exp_q16(logit.saturating_sub(max_logit)));
        total_w = total_w.saturating_add(w);
        if let Some(slot) = weights.get_mut(idx) {
            *slot = w;
        }
    }
    if total_w == 0 {
        return out;
    }
    let mut rems = [0u64; K];
    let mut floor_sum = 0u16;
    for (idx, &w) in weights.iter().enumerate() {
        let scaled = w.saturating_mul(1_000);
        let floor_val = (scaled / total_w) as u16;
        floor_sum = floor_sum.saturating_add(floor_val);
        if let Some(slot) = out.get_mut(idx) {
            *slot = floor_val;
        }
        if let Some(rslot) = rems.get_mut(idx) {
            *rslot = scaled % total_w;
        }
    }
    let needed = usize::from(1_000u16.saturating_sub(floor_sum));
    let mut used = [false; K];
    for _ in 0..needed {
        let mut best_idx = None;
        let mut best_rem = 0u64;
        let mut best_w = 0u64;
        for idx in 0..K {
            if used.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let r = rems.get(idx).copied().unwrap_or(0);
            let w = weights.get(idx).copied().unwrap_or(0);
            let better = match best_idx {
                None => true,
                Some(_) => r > best_rem || (r == best_rem && w > best_w),
            };
            if better {
                best_idx = Some(idx);
                best_rem = r;
                best_w = w;
            }
        }
        if let Some(idx) = best_idx {
            if let Some(u) = used.get_mut(idx) {
                *u = true;
            }
            if let Some(slot) = out.get_mut(idx) {
                *slot = slot.saturating_add(1);
            }
        } else {
            break;
        }
    }
    out
}

#[must_use]
pub fn shannon_entropy_milli_slice(probs_milli: &[u16], k: usize) -> u16 {
    let probs = probs_milli.get(..k).unwrap_or(probs_milli);
    let len = probs.len();
    if !(DECISION2_MIN_OPTIONS..=DECISION2_MAX_OPTIONS).contains(&len) {
        return 0;
    }
    let ln_k = u64::from(*LN_K_Q16.get(len).unwrap_or(&0));
    if ln_k == 0 {
        return 0;
    }
    let mut sum_q16 = 0u64;
    for &p in probs {
        let idx = usize::from(p.min(1_000));
        let term = u64::from(*NEG_P_LN_P_Q16.get(idx).unwrap_or(&0));
        sum_q16 = sum_q16.saturating_add(term);
    }
    ((sum_q16.saturating_mul(1_000) + ln_k / 2) / ln_k).min(1_000) as u16
}

#[must_use]
pub fn shannon_entropy_milli(probs_milli: &[u16]) -> u16 {
    shannon_entropy_milli_slice(probs_milli, probs_milli.len())
}

#[must_use]
pub fn margin_milli(probs_milli: &[u16]) -> u16 {
    let mut top1 = 0u16;
    let mut top2 = 0u16;
    for &p in probs_milli {
        if p >= top1 {
            top2 = top1;
            top1 = p;
        } else if p > top2 {
            top2 = p;
        }
    }
    top1.saturating_sub(top2)
}

#[must_use]
pub fn expected_rubric_milli(probs_milli: &[u16]) -> u32 {
    let mut acc = 0u32;
    for (idx, &p) in probs_milli.iter().enumerate() {
        acc = acc.saturating_add((idx as u32).saturating_mul(u32::from(p)));
    }
    acc
}

#[must_use]
pub fn spread_confidence_milli_slice(probs_milli: &[u16], k: usize, is_score: bool) -> u16 {
    let probs = probs_milli.get(..k).unwrap_or(probs_milli);
    let len = probs.len();
    if len < DECISION2_MIN_OPTIONS {
        return 0;
    }
    let entropy = shannon_entropy_milli_slice(probs, len);
    let ent_conf = 1_000u16.saturating_sub(entropy);
    if !is_score {
        let margin = margin_milli(probs);
        return ent_conf.min(margin.saturating_add(350).min(1_000));
    }
    let mean_milli = u128::from(expected_rubric_milli(probs));
    let mut var_micro = 0u128;
    for (idx, &p) in probs.iter().enumerate() {
        let level_milli = (idx as u128).saturating_mul(1_000);
        let diff = match level_milli.cmp(&mean_milli) {
            Ordering::Greater => level_milli - mean_milli,
            Ordering::Less => mean_milli - level_milli,
            Ordering::Equal => 0,
        };
        var_micro = var_micro.saturating_add(u128::from(p).saturating_mul(diff * diff));
    }
    let sigma_1e6 = isqrt_u128(var_micro.saturating_mul(1_000));
    let span = ((len - 1) as u128).saturating_mul(1_000).max(1);
    let norm_std_milli = (sigma_1e6 / span).min(1_000) as u16;
    let disp_conf = 1_000u16.saturating_sub(norm_std_milli.saturating_mul(2).min(1_000));
    let weight = 400u32 + (600u32 * u32::from(disp_conf)) / 1_000;
    ((u32::from(ent_conf) * weight) / 1_000).min(1_000) as u16
}

#[must_use]
pub fn spread_confidence_milli(probs_milli: &[u16], is_score_rubric: bool) -> u16 {
    spread_confidence_milli_slice(probs_milli, probs_milli.len(), is_score_rubric)
}
