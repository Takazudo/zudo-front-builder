use crate::ValueStatus;
use lightningcss::{
    properties::{Property, PropertyId},
    stylesheet::ParserOptions,
};

pub(crate) fn clamp(suffix: &str) -> Result<(String, ValueStatus), String> {
    let invalid = || {
        "line-clamp requires a nonnegative integer, a numeric CSS calculation or a custom property"
            .to_owned()
    };
    let Some(input) = suffix.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        let number = suffix.parse::<i32>().map_err(|_| invalid())?;
        if number < 0 || number.to_string() != suffix {
            return Err(invalid());
        }
        return Ok((number.to_string(), ValueStatus::Verified));
    };

    // Lightning's integer grammar cannot parse calc(). Its number grammar
    // validates dimensions and variables before we check the computed count.
    let (value, status) =
        super::super::arbitrary::validate("flex-grow", input).map_err(|_| invalid())?;
    if status == ValueStatus::Verified {
        let count = value.trim();
        if count.bytes().all(|c| c.is_ascii_digit()) {
            count.parse::<i32>().map_err(|_| invalid())?;
        } else if ["calc(", "min(", "max(", "clamp("]
            .iter()
            .any(|prefix| count.starts_with(prefix))
        {
            let parsed = Property::parse_string(
                PropertyId::from("flex-grow"),
                count,
                ParserOptions::default(),
            );
            if !matches!(parsed, Ok(Property::FlexGrow(number, _))
                if (0.0..2147483648.0).contains(&number) && number.fract() == 0.0)
            {
                return Err(invalid());
            }
        } else {
            return Err(invalid());
        }
    }
    Ok((value, status))
}
