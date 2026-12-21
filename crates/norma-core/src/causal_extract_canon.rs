use super::TRIM_PUNCT;

pub(crate) fn canonicalize_relation_inner(raw: &str) -> String {
    let lower = raw
        .trim()
        .trim_matches(TRIM_PUNCT)
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut s = lower.as_str();
    while let Some(rest) = s
        .strip_prefix("the ")
        .or_else(|| s.strip_prefix("a "))
        .or_else(|| s.strip_prefix("an "))
        .or_else(|| s.strip_prefix("current "))
        .or_else(|| s.strip_prefix("present "))
    {
        s = rest.trim_start();
    }
    let mapped = match s {
        "educated at"
        | "graduated from"
        | "studied at"
        | "attended"
        | "alma mater"
        | "educational institution"
        | "education"
        | "school"
        | "university"
        | "college"
        | "毕业于"
        | "就读于"
        | "母校"
        | "学历" => "education",
        "born in" | "birthplace" | "birth place" | "place of birth" | "出生于" | "出生地" => {
            "birthplace"
        }
        "died in" | "pass away" | "passed away" | "passed away in" | "place of death"
        | "death place" | "deathplace" | "location of death" | "去世于" | "逝世于" | "卒于" => {
            "death_place"
        }
        "location of work" | "work location" | "place of work" | "工作地点" => "work_location",
        "lives in" | "live in" | "lived in" | "resides in" | "reside in" | "resided in"
        | "moved to" | "relocated to" | "located in" | "based in" | "headquartered in"
        | "location" | "residence" | "city" | "hometown" | "住在" | "居住在" | "搬到"
        | "搬到了" | "位于" | "坐落于" | "总部位于" => "location",
        "works at" | "work at" | "worked at" | "works for" | "work for" | "worked for"
        | "employed at" | "employed by" | "employer" | "company" | "organization" | "workplace"
        | "工作" | "就职于" | "公司" | "雇主" => "employer",
        "married to" | "spouse" | "wife" | "husband" | "partner" | "配偶" | "妻子" | "丈夫"
        | "伴侣" => "spouse",
        "authored" | "wrote" | "written by" | "authored by" | "author" | "writer" | "撰写"
        | "撰写了" | "作者" => "author",
        "founded" | "created" | "founded by" | "created by" | "co-founded by" | "founder"
        | "creator" | "co-founder" | "cofounder" | "创立" | "创立了" | "创始人" => {
            "founder"
        }
        "work"
        | "notable work"
        | "notable_work"
        | "famous for"
        | "known for"
        | "work created"
        | "work that was created" => "notable_work",
        "chairperson" | "chair" | "chairman" | "chairwoman" | "head" | "leader" | "主席"
        | "负责人" | "领导人" => "chairperson",
        "capital" | "capital city" | "首都" | "首府" => "capital",
        "headquarters" | "headquarters location" | "location of headquarters" | "hq" | "总部" => {
            "headquarters"
        }
        "ceo" | "chief executive officer" | "首席执行官" => "ceo",
        "director" | "directed" | "directed by" | "导演" | "总监" => "director",
        "developer" | "developed" | "developed by" | "开发者" | "开发商" => "developer",
        "performer" | "performed" | "performed by" | "表演者" => "performer",
        "music genre" | "type of music" | "genre of music" | "musical genre" => "music_genre",
        "religion" | "religious affiliation" | "faith" | "denomination" | "宗教" | "信仰" => {
            "religion"
        }
        "mentor" | "advisor" | "导师" => "mentor",
        "father" | "dad" | "父亲" => "father",
        "mother" | "mom" | "母亲" => "mother",
        "parent" | "parents" | "父母" => "parent",
        "sister" | "姐妹" | "姐姐" | "妹妹" => "sister",
        "brother" | "兄弟" | "哥哥" | "弟弟" => "brother",
        "friend" | "best friend" | "朋友" => "friend",
        "hobby" | "hobbies" | "pastime" | "爱好" => "hobby",
        "pet" | "宠物" => "pet",
        "language" | "written language" | "native language" | "official language" | "语言" => {
            "language"
        }
        "country of citizenship"
        | "citizenship"
        | "nationality"
        | "citizen of"
        | "citizen"
        | "国籍" => "nationality",
        "country of origin" | "origin" | "place of origin" | "originates from"
        | "originated in" | "originated from" | "has its origin in" | "起源地" | "原籍" => {
            "country_of_origin"
        }
        "sport" | "sport associated with" | "associated sport" | "sports" | "运动" | "体育项目" => {
            "sport"
        }
        "position" | "plays the position" | "position played" | "playing position" | "位置" => {
            "position"
        }
        "occupation" | "profession" | "job" | "job title" | "field of work" | "work field"
        | "职业" => "occupation",
        "political party" | "政党" => "political_party",
        "head of government" | "政府首脑" => "head_of_government",
        "head of state" | "current head of state" | "国家元首" => "head_of_state",
        "currency" | "货币" => "currency",
        "country" | "nation" | "国家" => "country",
        "continent" | "大洲" => "continent",
        "state" | "province" | "州" | "省" => "state",
        _ => return to_snake_case(s),
    };
    mapped.to_string()
}

fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_under = false;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
            prev_under = false;
        } else if (matches!(ch, '-' | '_') || ch.is_whitespace()) && !prev_under && !out.is_empty()
        {
            out.push('_');
            prev_under = true;
        }
    }
    out.trim_end_matches('_').to_string()
}
