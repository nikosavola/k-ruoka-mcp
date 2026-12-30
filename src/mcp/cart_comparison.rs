use crate::types::{Basket, DEFAULT_UNIT, discounts::cents};

pub(super) fn baseline(basket: &Basket, store: &str, ean: &str) -> Result<u32, &'static str> {
    if basket.user_info.display().is_none()
        || basket.id.is_empty()
        || store.is_empty()
        || basket.store.as_ref().is_none_or(|s| s.id != store)
    {
        return Err("Cannot confirm a signed-in cart for this store.");
    }

    let mut lines = basket.items.iter().filter(|item| item.ean == ean);
    let line = lines
        .next()
        .ok_or("Reference EAN is missing from the cart.")?;
    if ean.trim().is_empty() || lines.next().is_some() || !line.is_known_product() {
        return Err("Cannot identify a unique cart product for this EAN.");
    }

    // Some goods ordered by the piece are charged by weight at picking.
    if line.amount_info.unit != DEFAULT_UNIT
        || !line.pricing.as_ref().is_some_and(|p| {
            !p.is_approximate
                && p.unit.as_deref() == Some(DEFAULT_UNIT)
                && p.price.and_then(cents).is_some_and(|price| price > 0)
        })
    {
        return Err("Cart comparison requires a fixed price per piece.");
    }

    let amount = line.amount_info.amount;
    if !(1.0..=f64::from(u32::MAX)).contains(&amount) || amount.fract() != 0.0 {
        return Err("Expected a positive whole number of packs in the cart.");
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The amount is a whole number in the positive u32 range."
    )]
    Ok(amount as u32)
}

pub(super) fn eligible_alternative(basket: &Basket, ean: &str) -> bool {
    // Merging two lines could change bundle eligibility on the existing packs.
    !ean.trim().is_empty() && !basket.items.iter().any(|item| item.ean == ean)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cart() -> Basket {
        serde_json::from_value(json!({
            "id": "basket", "store": {"id": "A"}, "userInfo": {"firstName": "Test"},
            "items": [{
                "id": "line", "ean": "123", "productDetails": {"attributes": {}},
                "amountInfo": {"amount": 2, "unit": "kpl"},
                "pricing": {"price": 3.25, "unit": "kpl", "isApproximate": false}
            }]
        }))
        .unwrap()
    }

    #[test]
    fn compares_a_unique_product_in_the_signed_in_store() {
        let mut basket = cart();
        assert_eq!(baseline(&basket, "A", "123"), Ok(2));
        assert!(eligible_alternative(&basket, "456"));
        assert!(!eligible_alternative(&basket, "123"));
        assert!(!eligible_alternative(&basket, ""));
        assert!(baseline(&basket, "A", "line").is_err());
        assert!(baseline(&basket, "B", "123").is_err());
        basket.items.push(basket.items[0].clone());
        assert!(baseline(&basket, "A", "123").is_err());
        basket.items.pop();
        basket.user_info = crate::types::UserInfo::default();
        assert!(baseline(&basket, "A", "123").is_err());
    }

    #[test]
    fn rejects_weight_pricing_and_invalid_quantities() {
        let mut basket = cart();
        for amount in [
            0.0,
            -1.0,
            1.5,
            f64::NAN,
            f64::INFINITY,
            f64::from(u32::MAX) + 1.0,
        ] {
            basket.items[0].amount_info.amount = amount;
            assert!(baseline(&basket, "A", "123").is_err(), "{amount}");
        }
        let mut basket = cart();
        basket.items[0].pricing.as_mut().unwrap().unit = Some("kg".into());
        assert!(baseline(&basket, "A", "123").is_err());
        basket.items[0].pricing = None;
        assert!(baseline(&basket, "A", "123").is_err());
    }
}
