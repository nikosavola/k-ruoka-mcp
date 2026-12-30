use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProductFacts {
    ingredients: Option<String>,
    country_of_origin: Option<String>,
    /// Explicit catalogue labels only. Missing claims and allergens are unknown.
    labels: Vec<String>,
    contains: Option<Vec<String>>,
    may_contain: Option<Vec<String>>,
    free_from: Option<Vec<String>>,
    nutrition: Vec<Nutrition>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Nutrition {
    basis: String,
    preparation_state: Option<String>,
    energy_kcal: Option<f64>,
    fat_g: Option<f64>,
    saturated_fat_g: Option<f64>,
    carbohydrates_g: Option<f64>,
    sugars_g: Option<f64>,
    fibre_g: Option<f64>,
    protein_g: Option<f64>,
    salt_g: Option<f64>,
}

fn localized(value: &Value) -> Option<String> {
    ["fi", "en", "sv"].into_iter().find_map(|lang| {
        value[lang]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

fn allergens(value: &Value) -> Option<Vec<String>> {
    ["fi", "en", "sv"].into_iter().find_map(|lang| {
        let list = value[lang].as_array()?;
        if list.is_empty() {
            return None;
        }
        list.iter()
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect()
    })
}

impl Nutrition {
    fn parse(value: &Value) -> Option<Self> {
        let nutrients = &value["nutrients"];
        let amount = |key: &str| nutrients[key]["amount"].as_f64();
        Some(Self {
            basis: localized(&value["basis"])?,
            preparation_state: localized(&value["preparationState"]),
            energy_kcal: nutrients["energyKcal"].as_f64(),
            fat_g: amount("fat"),
            saturated_fat_g: amount("fatSaturated"),
            carbohydrates_g: amount("carbohydrates"),
            sugars_g: amount("carbohydratesSugar"),
            fibre_g: amount("nutritionalFiber"),
            protein_g: amount("protein"),
            salt_g: amount("salt"),
        })
    }
}

impl ProductFacts {
    pub(crate) fn parse(attrs: &Value, ean: &str) -> Option<Self> {
        if attrs["ean"].as_str()? != ean {
            return None;
        }
        let allergens_by_type = &attrs["localizedAllergens"];
        let mut labels = Vec::new();
        for (field, key) in [
            ("localizedNutritionalAttributes", "attribute"),
            ("responsibility", "name"),
        ] {
            for label in attrs[field].as_array().into_iter().flatten() {
                if let Some(code) = label[key].as_str().filter(|s| !s.is_empty()) {
                    labels.push(code.to_owned());
                }
            }
        }
        Some(Self {
            ingredients: localized(&attrs["productContents"]),
            country_of_origin: attrs["origin"]["countryOfOrigin"]
                .as_str()
                .map(str::to_owned),
            labels,
            contains: allergens(&allergens_by_type["contains"]),
            may_contain: allergens(&allergens_by_type["mayContain"]),
            free_from: allergens(&allergens_by_type["freeFrom"]),
            nutrition: attrs["nutritionalContents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Nutrition::parse)
                .collect(),
        })
    }
}
