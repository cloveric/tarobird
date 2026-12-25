//! A closed set of texts, like `z.enum([...])` and the type made from it.

/// Declares enums whose variants stand for texts: in JSON, in a schema and when
/// shown. `NAMES` and `ALL` keep the order of the declaration.
#[macro_export]
macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($(#[$inner:meta])* $variant:ident = $text:literal),* $(,)? })*) => { $(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$inner])* $variant),* }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];
            pub const NAMES: &'static [&'static str] = &[$($text),*];
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),* }
            }
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($text => Some(Self::$variant),)* _ => None }
            }
            pub fn schema() -> $crate::z::Schema {
                $crate::z::choice(Self::NAMES.iter().copied())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl From<$name> for $crate::Value {
            fn from(value: $name) -> Self {
                value.as_str().into()
            }
        }

        impl $crate::serde::Serialize for $name {
            fn serialize<S: $crate::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let name = <String as $crate::serde::Deserialize>::deserialize(deserializer)?;
                Self::from_name(&name).ok_or_else(|| $crate::serde::de::Error::unknown_variant(&name, Self::NAMES))
            }
        }
    )* };
}

#[cfg(test)]
mod tests {
    use crate::json;

    names! {
        /// With a default.
        #[derive(Default)]
        Fruit { #[default] Apple = "apple", KiwiFruit = "kiwi-fruit" }
        Empty {}
    }

    #[test]
    fn names_stand_for_their_variants() {
        assert_eq!((Fruit::default(), Fruit::from_name("kiwi-fruit"), Fruit::from_name("Apple")), (Fruit::Apple, Some(Fruit::KiwiFruit), None));
        assert_eq!((Fruit::ALL, Fruit::NAMES), (&[Fruit::Apple, Fruit::KiwiFruit][..], &["apple", "kiwi-fruit"][..]));
        assert_eq!(serde_json::to_value(Fruit::KiwiFruit).unwrap(), json!("kiwi-fruit"));
        assert_eq!(serde_json::from_value::<Fruit>(json!("apple")).unwrap(), Fruit::Apple);
        assert!(
            serde_json::from_value::<Fruit>(json!("pear")).unwrap_err().to_string().starts_with("unknown variant `pear`, expected `apple` or `kiwi-fruit`")
        );
        assert!(Fruit::schema().parse(&json!("apple")).is_ok() && Fruit::schema().parse(&json!(1)).is_err());
        assert!(Empty::ALL.is_empty());
    }
}
