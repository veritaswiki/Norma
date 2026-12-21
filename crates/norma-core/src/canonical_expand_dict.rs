use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ExtendedConceptFacet {
    MaritalRelationship,
    NationalityOrigin,
    HobbiesActivities,
    EducationCareer,
    FamilyPets,
    HealthSelfCare,
    TravelEvents,
    ShoppingCoupons,
    PreferencesHabits,
    DietFood,
    ResidenceLocation,
    RulePolicy,
}

impl ExtendedConceptFacet {
    pub const ALL: [Self; 12] = [
        Self::MaritalRelationship,
        Self::NationalityOrigin,
        Self::HobbiesActivities,
        Self::EducationCareer,
        Self::FamilyPets,
        Self::HealthSelfCare,
        Self::TravelEvents,
        Self::ShoppingCoupons,
        Self::PreferencesHabits,
        Self::DietFood,
        Self::ResidenceLocation,
        Self::RulePolicy,
    ];
}

const PACKED_FACET_TERMS: &str = concat!(
    "married\0marry\0marriage\0single\0divorce\0engaged\0wedding\0spouse\0husband\0wife\0partner\0boyfriend\0girlfriend\0dating\0relationship\0anniversary\0couple\0已婚\0单身\0离婚\0结婚\0配偶\0丈夫\0妻子\0伴侣",
    "\x01",
    "nationality\0citizen\0origin\0hometown\0homeland\0native\0birth\0birthplace\0country\0heritage\0ancestry\0immigrant\0passport\0culture\0language\0abroad\0foreign\0国籍\0籍贯\0故乡\0老家\0出生\0移民\0护照",
    "\x01",
    "hobby\0pastime\0paint\0draw\0pottery\0craft\0knit\0bake\0cook\0garden\0hike\0camp\0swim\0run\0cycle\0yoga\0dance\0music\0guitar\0piano\0photography\0sport\0volunteer\0爱好\0绘画\0陶艺\0烘焙\0徒步\0露营\0瑜伽\0阅读\0摄影",
    "\x01",
    "job\0work\0career\0profession\0occupation\0office\0company\0colleague\0manager\0engineer\0counselor\0salary\0interview\0intern\0retire\0school\0college\0university\0degree\0major\0graduate\0study\0student\0course\0teacher\0professor\0学校\0大学\0学位\0专业\0毕业\0职业\0工作\0公司",
    "\x01",
    "pet\0dog\0cat\0animal\0puppy\0kitten\0adopt\0shelter\0vet\0family\0parent\0mother\0mom\0father\0dad\0child\0son\0daughter\0sibling\0brother\0sister\0grandparent\0aunt\0uncle\0cousin\0家庭\0父母\0孩子\0儿子\0女儿\0兄弟\0姐妹\0宠物\0领养",
    "\x01",
    "doctor\0physician\0dr\0clinic\0medical\0health\0hospital\0dentist\0therapy\0medicine\0symptom\0allergy\0prescription\0therapist\0counseling\0mental\0stress\0anxiety\0sleep\0exercise\0workout\0gym\0fitness\0meditation\0wellness\0recovery\0健康\0医疗\0医院\0过敏\0药物\0治疗\0心理\0睡眠\0健身",
    "\x01",
    "travel\0trip\0vacation\0holiday\0flight\0airport\0hotel\0itinerary\0ticket\0beach\0mountain\0museum\0concert\0festival\0parade\0conference\0workshop\0party\0celebration\0ceremony\0reunion\0picnic\0visit\0旅行\0旅游\0度假\0航班\0酒店\0行程\0音乐会\0节日\0会议\0派对",
    "\x01",
    "buy\0purchase\0spend\0cost\0paid\0price\0shop\0store\0market\0mall\0order\0budget\0discount\0coupon\0voucher\0promo\0deal\0sale\0refund\0return\0receipt\0warranty\0shipping\0delivery\0brand\0gift\0subscription\0购物\0商店\0购买\0订单\0折扣\0优惠券\0促销\0退款\0快递",
    "\x01",
    "prefer\0preference\0favorite\0favourite\0like\0love\0enjoy\0dislike\0hate\0avoid\0habit\0routine\0daily\0weekly\0morning\0evening\0style\0color\0genre\0taste\0custom\0default\0usually\0偏好\0喜欢\0最爱\0讨厌\0避免\0习惯\0日常\0风格\0口味",
    "\x01",
    "diet\0food\0meal\0breakfast\0lunch\0dinner\0snack\0dessert\0restaurant\0cafe\0coffee\0tea\0recipe\0vegetarian\0vegan\0gluten\0dairy\0organic\0spicy\0sweet\0seafood\0fruit\0vegetable\0grocery\0bakery\0饮食\0食物\0早餐\0午餐\0晚餐\0餐厅\0咖啡\0素食\0忌口",
    "\x01",
    "move\0relocate\0moved\0hometown\0live\0residence\0home\0house\0apartment\0city\0town\0address\0condo\0roommate\0neighbor\0neighborhood\0suburb\0downtown\0state\0province\0region\0rent\0lease\0mortgage\0commute\0local\0居住\0住所\0地址\0房子\0公寓\0室友\0城市\0搬家\0租房",
    "\x01",
    "rule\0policy\0guideline\0constraint\0requirement\0standard\0protocol\0procedure\0compliance\0permission\0approval\0forbid\0forbidden\0prohibit\0restrict\0mandatory\0must\0format\0schema\0invariant\0limit\0privacy\0security\0规则\0政策\0规范\0约束\0要求\0标准\0禁止\0限制\0隐私"
);

static UNPACKED_FACET_TERMS: LazyLock<[Box<[&'static str]>; 12]> = LazyLock::new(|| {
    let mut slots: [Vec<&'static str>; 12] = std::array::from_fn(|_| Vec::new());
    for (idx, chunk) in PACKED_FACET_TERMS.split('\x01').enumerate() {
        if let Some(slot) = slots.get_mut(idx) {
            slot.extend(chunk.split('\0').filter(|t| !t.is_empty()));
        }
    }
    slots.map(Vec::into_boxed_slice)
});

#[must_use]
pub fn extended_facet_terms(facet: ExtendedConceptFacet) -> &'static [&'static str] {
    let idx = match facet {
        ExtendedConceptFacet::MaritalRelationship => 0,
        ExtendedConceptFacet::NationalityOrigin => 1,
        ExtendedConceptFacet::HobbiesActivities => 2,
        ExtendedConceptFacet::EducationCareer => 3,
        ExtendedConceptFacet::FamilyPets => 4,
        ExtendedConceptFacet::HealthSelfCare => 5,
        ExtendedConceptFacet::TravelEvents => 6,
        ExtendedConceptFacet::ShoppingCoupons => 7,
        ExtendedConceptFacet::PreferencesHabits => 8,
        ExtendedConceptFacet::DietFood => 9,
        ExtendedConceptFacet::ResidenceLocation => 10,
        ExtendedConceptFacet::RulePolicy => 11,
    };
    UNPACKED_FACET_TERMS
        .get(idx)
        .map_or(&[], |boxed| boxed.as_ref())
}

#[cfg(test)]
mod tests {
    use super::super::expand_query_with_concepts;
    use super::*;

    #[test]
    fn packed_dict_preserves_all_facets_and_expands_domain_neutral_equivalences() {
        for facet in ExtendedConceptFacet::ALL {
            let terms = extended_facet_terms(facet);
            assert!(!terms.is_empty(), "empty terms for {facet:?}");
            assert!(terms.iter().all(|t| !t.is_empty() && !t.contains('\0')));
        }
        let doc_exp = expand_query_with_concepts("How many doctor appointments did I have?", 12);
        for w in ["physician", "dr", "clinic", "medical"] {
            assert!(doc_exp.iter().any(|t| t == w), "missing {w} in {doc_exp:?}");
        }
        let buy_exp = expand_query_with_concepts("How much did I spend when buying a mug?", 12);
        for w in ["buy", "purchase", "cost", "paid"] {
            assert!(buy_exp.iter().any(|t| t == w), "missing {w} in {buy_exp:?}");
        }
        let move_exp = expand_query_with_concepts("Where did she move from?", 12);
        for w in ["relocate", "moved", "hometown"] {
            assert!(
                move_exp.iter().any(|t| t == w),
                "missing {w} in {move_exp:?}"
            );
        }
        let job_exp = expand_query_with_concepts("What is her job?", 12);
        for w in ["work", "career", "profession"] {
            assert!(job_exp.iter().any(|t| t == w), "missing {w} in {job_exp:?}");
        }
        let pet_exp = expand_query_with_concepts("Does she have a pet?", 12);
        for w in ["dog", "cat", "animal"] {
            assert!(pet_exp.iter().any(|t| t == w), "missing {w} in {pet_exp:?}");
        }
    }
}
