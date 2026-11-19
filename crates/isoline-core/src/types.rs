use std::fmt;

/// A runtime value type. Every value is a field over the `uv` domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Float,
    /// Compile-time-only integer (must constant-fold). Coerces to `Float`.
    Int,
    Vec2,
    Vec3,
    Vec4,
    /// Linear RGBA. Outputs of this type are sRGB-encoded for 8/16-bit formats.
    Color,
    /// Signed distance in uv units (negative inside).
    Sdf,
}

impl Type {
    /// Number of scalar components (IR registers) this type occupies.
    pub fn components(self) -> usize {
        match self {
            Type::Float | Type::Int | Type::Sdf => 1,
            Type::Vec2 => 2,
            Type::Vec3 => 3,
            Type::Vec4 | Type::Color => 4,
        }
    }

    pub fn is_scalar(self) -> bool {
        self.components() == 1
    }

    /// The vector type with `n` components (1 => Float).
    pub fn vec(n: usize) -> Type {
        match n {
            1 => Type::Float,
            2 => Type::Vec2,
            3 => Type::Vec3,
            4 => Type::Vec4,
            _ => panic!("no vector type with {n} components"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Type::Float => "float",
            Type::Int => "int",
            Type::Vec2 => "vec2",
            Type::Vec3 => "vec3",
            Type::Vec4 => "vec4",
            Type::Color => "color",
            Type::Sdf => "sdf",
        }
    }

    pub fn from_name(s: &str) -> Option<Type> {
        Some(match s {
            "float" => Type::Float,
            "int" => Type::Int,
            "vec2" => Type::Vec2,
            "vec3" => Type::Vec3,
            "vec4" => Type::Vec4,
            "color" => Type::Color,
            "sdf" => Type::Sdf,
            _ => return None,
        })
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
