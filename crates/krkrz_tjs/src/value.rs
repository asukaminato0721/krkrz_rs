use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    num::NonZeroU64,
    ops::Deref,
    sync::{Arc, OnceLock},
};

/// Compute Kirikiri's `tTJSCustomObject` member hash (stops at embedded NUL).
pub(crate) fn tjs_hash(key: &[u16]) -> u32 {
    let mut hash = 0u32;
    for unit in key.iter().take_while(|unit| **unit != 0) {
        hash = hash.wrapping_add(u32::from(*unit));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    if hash == 0 { u32::MAX } else { hash }
}

const INLINE_STRING_CAP: usize = 16;

#[derive(Debug)]
enum StringRepr {
    Inline {
        len: u8,
        buf: [u16; INLINE_STRING_CAP],
    },
    Heap(Box<[u16]>),
}

#[derive(Debug)]
struct TjsStringData {
    hash: u32,
    repr: StringRepr,
}

/// Immutable, O(1)-clonable UTF-16 TJS string with a precomputed TJS hash.
/// Preserves isolated UTF-16 surrogates and embedded NULs.
#[derive(Clone)]
pub struct TjsString(Arc<TjsStringData>);

impl TjsString {
    pub fn empty() -> Self {
        static EMPTY: OnceLock<TjsString> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::from_units_slice(&[]))
            .clone()
    }

    pub fn from_units_slice(units: &[u16]) -> Self {
        if units.len() <= INLINE_STRING_CAP {
            let mut buf = [0u16; INLINE_STRING_CAP];
            buf[..units.len()].copy_from_slice(units);
            Self(Arc::new(TjsStringData {
                hash: tjs_hash(units),
                repr: StringRepr::Inline {
                    len: units.len() as u8,
                    buf,
                },
            }))
        } else {
            Self(Arc::new(TjsStringData {
                hash: tjs_hash(units),
                repr: StringRepr::Heap(units.into()),
            }))
        }
    }

    pub fn from_units(units: Vec<u16>) -> Self {
        if units.is_empty() {
            Self::empty()
        } else if units.len() <= INLINE_STRING_CAP {
            Self::from_units_slice(&units)
        } else {
            let hash = tjs_hash(&units);
            Self(Arc::new(TjsStringData {
                hash,
                repr: StringRepr::Heap(units.into_boxed_slice()),
            }))
        }
    }

    pub fn from_str_value(text: &str) -> Self {
        if text.is_empty() {
            return Self::empty();
        }
        let mut inline = [0u16; INLINE_STRING_CAP];
        let mut len = 0usize;
        let mut iter = text.encode_utf16();
        let mut overflow = None;
        while overflow.is_none() {
            if let Some(unit) = iter.next() {
                if len < INLINE_STRING_CAP {
                    inline[len] = unit;
                    len += 1;
                } else {
                    overflow = Some(unit);
                }
            } else {
                return Self(Arc::new(TjsStringData {
                    hash: tjs_hash(&inline[..len]),
                    repr: StringRepr::Inline {
                        len: len as u8,
                        buf: inline,
                    },
                }));
            }
        }
        let mut vec = Vec::with_capacity(len + 1 + iter.size_hint().0);
        vec.extend_from_slice(&inline[..len]);
        if let Some(unit) = overflow {
            vec.push(unit);
        }
        vec.extend(iter);
        let hash = tjs_hash(&vec);
        Self(Arc::new(TjsStringData {
            hash,
            repr: StringRepr::Heap(vec.into_boxed_slice()),
        }))
    }

    pub fn as_slice(&self) -> &[u16] {
        match &self.0.repr {
            StringRepr::Inline { len, buf } => &buf[..usize::from(*len)],
            StringRepr::Heap(slice) => slice,
        }
    }

    #[inline]
    pub(crate) fn tjs_hash(&self) -> u32 {
        self.0.hash
    }

    pub fn to_utf8_lossy(&self) -> String {
        String::from_utf16_lossy(self.as_slice())
    }
}

impl Default for TjsString {
    fn default() -> Self {
        Self::empty()
    }
}

impl Deref for TjsString {
    type Target = [u16];
    #[inline]
    fn deref(&self) -> &[u16] {
        self.as_slice()
    }
}

impl AsRef<[u16]> for TjsString {
    #[inline]
    fn as_ref(&self) -> &[u16] {
        self.as_slice()
    }
}

impl fmt::Debug for TjsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl PartialEq for TjsString {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.0.hash == other.0.hash && self.as_slice() == other.as_slice())
    }
}

impl Eq for TjsString {}

impl PartialEq<[u16]> for TjsString {
    fn eq(&self, other: &[u16]) -> bool {
        self.as_slice() == other
    }
}

impl PartialEq<Vec<u16>> for TjsString {
    fn eq(&self, other: &Vec<u16>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialOrd for TjsString {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TjsString {
    fn cmp(&self, other: &Self) -> Ordering {
        if Arc::ptr_eq(&self.0, &other.0) {
            Ordering::Equal
        } else {
            self.as_slice().cmp(other.as_slice())
        }
    }
}

impl Hash for TjsString {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash.hash(state);
        self.as_slice().hash(state);
    }
}

impl From<Vec<u16>> for TjsString {
    fn from(units: Vec<u16>) -> Self {
        Self::from_units(units)
    }
}

impl From<&[u16]> for TjsString {
    fn from(units: &[u16]) -> Self {
        Self::from_units_slice(units)
    }
}

impl From<&str> for TjsString {
    fn from(text: &str) -> Self {
        Self::from_str_value(text)
    }
}

impl Serialize for TjsString {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TjsString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let units = Vec::<u16>::deserialize(deserializer)?;
        Ok(Self::from_units(units))
    }
}

/// Immutable, O(1)-clonable TJS octet buffer.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct TjsOctet(Arc<[u8]>);

impl TjsOctet {
    pub fn empty() -> Self {
        static EMPTY: OnceLock<TjsOctet> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self(Arc::from([] as [u8; 0])))
            .clone()
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self(Arc::from(bytes))
        }
    }

    pub fn from_slice(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self(Arc::from(bytes))
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Deref for TjsOctet {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for TjsOctet {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for TjsOctet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl From<Vec<u8>> for TjsOctet {
    fn from(bytes: Vec<u8>) -> Self {
        Self::from_bytes(bytes)
    }
}

impl From<&[u8]> for TjsOctet {
    fn from(bytes: &[u8]) -> Self {
        Self::from_slice(bytes)
    }
}

impl Serialize for TjsOctet {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TjsOctet {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        Ok(Self::from_bytes(bytes))
    }
}

#[derive(Serialize, Deserialize)]
struct ObjectRefSerde {
    object: Option<usize>,
    context: Option<usize>,
}

const fn encode_handle(id: usize) -> Option<NonZeroU64> {
    match (id as u64).checked_add(1) {
        Some(encoded) => NonZeroU64::new(encoded),
        None => None,
    }
}

const fn decode_handle(encoded: Option<NonZeroU64>) -> Option<usize> {
    match encoded {
        Some(value) => Some((value.get() - 1) as usize),
        None => None,
    }
}

/// An arena-owned dispatch object and its optional bound `this` context.
/// Packed into 16 bytes so `Value` fits in 24 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "ObjectRefSerde", into = "ObjectRefSerde")]
pub struct ObjectRef {
    object: Option<NonZeroU64>,
    context: Option<NonZeroU64>,
}

impl ObjectRef {
    pub const NULL: Self = Self {
        object: None,
        context: None,
    };

    #[inline]
    pub const fn new(object: Option<usize>, context: Option<usize>) -> Self {
        Self {
            object: match object {
                Some(id) => encode_handle(id),
                None => None,
            },
            context: match context {
                Some(id) => encode_handle(id),
                None => None,
            },
        }
    }

    #[inline]
    pub const fn unbound(id: usize) -> Self {
        Self::new(Some(id), None)
    }

    #[inline]
    pub const fn bound(id: usize) -> Self {
        Self::new(Some(id), Some(id))
    }

    #[inline]
    pub const fn object(self) -> Option<usize> {
        decode_handle(self.object)
    }

    #[inline]
    pub const fn context(self) -> Option<usize> {
        decode_handle(self.context)
    }

    #[inline]
    pub const fn with_context(self, context: Option<usize>) -> Self {
        Self {
            object: self.object,
            context: match context {
                Some(id) => encode_handle(id),
                None => None,
            },
        }
    }

    #[inline]
    pub fn set_context(&mut self, context: Option<usize>) {
        self.context = context.and_then(encode_handle);
    }
}

impl fmt::Debug for ObjectRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObjectRef")
            .field("object", &self.object())
            .field("context", &self.context())
            .finish()
    }
}

impl From<ObjectRefSerde> for ObjectRef {
    fn from(repr: ObjectRefSerde) -> Self {
        Self::new(repr.object, repr.context)
    }
}

impl From<ObjectRef> for ObjectRefSerde {
    fn from(value: ObjectRef) -> Self {
        Self {
            object: value.object(),
            context: value.context(),
        }
    }
}

/// Strongly typed unary operator for bytecode dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Plus,
    Neg,
    Not,
    BitNot,
    ToInt,
    ToReal,
    ToString,
    TypeOf,
    CharCode,
    CharFromCode,
    IsValid,
    Invalidate,
}

impl UnaryOp {
    pub fn parse(op: &str) -> Result<Self> {
        Ok(match op {
            "+" => Self::Plus,
            "-" => Self::Neg,
            "!" => Self::Not,
            "~" => Self::BitNot,
            "int" => Self::ToInt,
            "real" => Self::ToReal,
            "string" => Self::ToString,
            "typeof" => Self::TypeOf,
            "#" => Self::CharCode,
            "$" => Self::CharFromCode,
            "isvalid" => Self::IsValid,
            "invalidate" => Self::Invalidate,
            _ => bail!("unsupported TJS unary operator {op}"),
        })
    }
}

/// Strongly typed binary operator for bytecode dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    LogicalAnd,
    LogicalOr,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Gt,
    Le,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    IntDiv,
    Rem,
    Add,
    Sub,
    Mul,
    Div,
    InContextOf,
    InstanceOf,
}

impl BinaryOp {
    pub fn parse(op: &str) -> Result<Self> {
        Ok(match op {
            "&&" => Self::LogicalAnd,
            "||" => Self::LogicalOr,
            "==" => Self::Eq,
            "!=" => Self::Ne,
            "===" => Self::StrictEq,
            "!==" => Self::StrictNe,
            "<" => Self::Lt,
            ">" => Self::Gt,
            "<=" => Self::Le,
            ">=" => Self::Ge,
            "&" => Self::BitAnd,
            "|" => Self::BitOr,
            "^" => Self::BitXor,
            "<<" => Self::Shl,
            ">>" => Self::Shr,
            ">>>" => Self::Ushr,
            "\\" => Self::IntDiv,
            "%" => Self::Rem,
            "+" => Self::Add,
            "-" => Self::Sub,
            "*" => Self::Mul,
            "/" => Self::Div,
            "incontextof" => Self::InContextOf,
            "instanceof" => Self::InstanceOf,
            _ => bail!("unsupported TJS binary operator {op}"),
        })
    }
}

/// TJS strings retain UTF-16 code units, including isolated surrogates.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Value {
    Void,
    Integer(i64),
    Real(f64),
    String(TjsString),
    Octet(TjsOctet),
    Object(ObjectRef),
}

const _: () = assert!(std::mem::size_of::<ObjectRef>() == 16);
const _: () = assert!(std::mem::size_of::<TjsString>() == 8);
const _: () = assert!(std::mem::size_of::<Value>() == 24);

impl Value {
    pub const NULL: Self = Self::Object(ObjectRef::NULL);

    /// Unbound object handle. The VM validates the ID when it is used.
    #[inline]
    pub const fn object(id: usize) -> Self {
        Self::Object(ObjectRef::unbound(id))
    }

    /// Object handle whose bound `this` context is itself.
    #[inline]
    pub const fn bound_object(id: usize) -> Self {
        Self::Object(ObjectRef::bound(id))
    }

    pub fn string(s: &str) -> Self {
        Self::String(TjsString::from_str_value(s))
    }

    pub fn from_utf16(units: impl Into<TjsString>) -> Self {
        Self::String(units.into())
    }

    pub fn octet(bytes: impl Into<TjsOctet>) -> Self {
        Self::Octet(bytes.into())
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Void => "void",
            Self::Integer(_) => "Integer",
            Self::Real(_) => "Real",
            Self::String(_) => "String",
            Self::Octet(_) => "Octet",
            Self::Object(_) => "Object",
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Void => String::new(),
            Self::Integer(n) => n.to_string(),
            Self::Real(n) => real_text(*n),
            Self::String(s) => s.to_utf8_lossy(),
            Self::Octet(bytes) => format!(
                "(octet)<% {} %>",
                bytes
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Self::Object(o) => {
                if o.object().is_none() {
                    "(object)(0x00000000)".into()
                } else {
                    format!("(object)({:?})", o.object())
                }
            }
        }
    }

    #[inline]
    pub fn to_tjs_string(&self) -> Result<TjsString> {
        match self {
            Self::String(s) => Ok(s.clone()),
            Self::Octet(_) => bail!("cannot convert TJS Octet to String"),
            Self::Void => Ok(TjsString::empty()),
            _ => Ok(TjsString::from_str_value(&self.text())),
        }
    }

    #[inline]
    pub fn number(&self) -> Result<Self> {
        Ok(match self {
            Self::Void => Self::Integer(0),
            Self::Integer(n) => Self::Integer(*n),
            Self::Real(n) => Self::Real(*n),
            Self::String(s) => parse_number(&s.to_utf8_lossy()),
            Self::Object(_) => bail!("cannot convert TJS Object to number"),
            Self::Octet(_) => bail!("cannot convert TJS Octet to number"),
        })
    }

    #[inline]
    pub fn integer(&self) -> Result<i64> {
        match self {
            Self::Integer(n) => Ok(*n),
            Self::Real(n) => Ok(*n as i64),
            Self::Void => Ok(0),
            _ => match self.number()? {
                Self::Integer(n) => Ok(n),
                Self::Real(n) => Ok(n as i64),
                _ => unreachable!(),
            },
        }
    }

    #[inline]
    pub fn real(&self) -> Result<f64> {
        match self {
            Self::Real(n) => Ok(*n),
            Self::Integer(n) => Ok(*n as f64),
            Self::Void => Ok(0.0),
            _ => match self.number()? {
                Self::Integer(n) => Ok(n as f64),
                Self::Real(n) => Ok(n),
                _ => unreachable!(),
            },
        }
    }

    #[inline]
    pub fn truth(&self) -> Result<bool> {
        Ok(match self {
            Self::Void => false,
            Self::Integer(n) => *n != 0,
            Self::Real(n) => *n != 0.0,
            Self::Object(o) => o.object().is_some(),
            Self::Octet(bytes) => !bytes.is_empty(),
            Self::String(_) => self.integer()? != 0,
        })
    }

    #[inline]
    pub fn strict_equal(&self, b: &Self) -> bool {
        self == b
    }

    #[inline]
    pub fn equal(&self, b: &Self) -> bool {
        match (self, b) {
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Octet(a), Self::Octet(b)) => a == b,
            (Self::Octet(_), _) | (_, Self::Octet(_)) => false,
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Object(_), _) | (_, Self::Object(_)) => false,
            (Self::String(_), _) | (_, Self::String(_)) => self.text() == b.text(),
            _ => self
                .real()
                .ok()
                .zip(b.real().ok())
                .is_some_and(|(a, b)| a == b),
        }
    }

    pub fn unary(&self, op: &str) -> Result<Self> {
        self.unary_op(UnaryOp::parse(op)?)
    }

    #[inline]
    pub fn unary_op(&self, op: UnaryOp) -> Result<Self> {
        Ok(match op {
            UnaryOp::Plus => self.number()?,
            UnaryOp::Neg => match self.number()? {
                Self::Integer(n) => Self::Integer(n.wrapping_neg()),
                Self::Real(n) => Self::Real(-n),
                _ => unreachable!(),
            },
            UnaryOp::Not => Self::Integer(i64::from(!self.truth()?)),
            UnaryOp::BitNot => Self::Integer(!self.integer()?),
            UnaryOp::ToInt => Self::Integer(self.integer()?),
            UnaryOp::ToReal => Self::Real(self.real()?),
            UnaryOp::ToString => Self::String(self.to_tjs_string()?),
            UnaryOp::TypeOf => Self::string(self.type_name()),
            UnaryOp::CharCode => match self {
                Self::String(s) => Self::Integer(s.first().copied().unwrap_or(0) as i64),
                Self::Octet(_) => bail!("cannot convert TJS Octet to String"),
                _ => Self::Integer(self.text().encode_utf16().next().unwrap_or(0) as i64),
            },
            UnaryOp::CharFromCode => Self::String(TjsString::from_units_slice(&[self.integer()? as u16])),
            UnaryOp::IsValid | UnaryOp::Invalidate => {
                bail!("operator {op:?} requires VM context")
            }
        })
    }

    pub fn binary(&self, op: &str, b: &Self) -> Result<Self> {
        self.binary_op(BinaryOp::parse(op)?, b)
    }

    #[inline]
    pub fn binary_op(&self, op: BinaryOp, b: &Self) -> Result<Self> {
        // Fast path for the most common integer arithmetic and comparison ops.
        if let (Self::Integer(lhs), Self::Integer(rhs)) = (self, b) {
            match op {
                BinaryOp::Add => return Ok(Self::Integer(lhs.wrapping_add(*rhs))),
                BinaryOp::Sub => return Ok(Self::Integer(lhs.wrapping_sub(*rhs))),
                BinaryOp::Mul => return Ok(Self::Integer(lhs.wrapping_mul(*rhs))),
                BinaryOp::Div => return Ok(Self::Real(*lhs as f64 / *rhs as f64)),
                BinaryOp::Eq | BinaryOp::StrictEq => return Ok(Self::Integer(i64::from(lhs == rhs))),
                BinaryOp::Ne | BinaryOp::StrictNe => return Ok(Self::Integer(i64::from(lhs != rhs))),
                BinaryOp::Lt => return Ok(Self::Integer(i64::from(lhs < rhs))),
                BinaryOp::Gt => return Ok(Self::Integer(i64::from(lhs > rhs))),
                BinaryOp::Le => return Ok(Self::Integer(i64::from(lhs <= rhs))),
                BinaryOp::Ge => return Ok(Self::Integer(i64::from(lhs >= rhs))),
                BinaryOp::BitAnd => return Ok(Self::Integer(lhs & rhs)),
                BinaryOp::BitOr => return Ok(Self::Integer(lhs | rhs)),
                BinaryOp::BitXor => return Ok(Self::Integer(lhs ^ rhs)),
                BinaryOp::Shl => return Ok(Self::Integer(lhs.wrapping_shl(*rhs as u32))),
                BinaryOp::Shr => return Ok(Self::Integer(lhs.wrapping_shr(*rhs as u32))),
                BinaryOp::Ushr => {
                    return Ok(Self::Integer((*lhs as u64).wrapping_shr(*rhs as u32) as i64));
                }
                BinaryOp::IntDiv | BinaryOp::Rem => {
                    if *rhs == 0 {
                        bail!("TJS integer division by zero");
                    }
                    return Ok(Self::Integer(if op == BinaryOp::Rem {
                        lhs.wrapping_rem(*rhs)
                    } else {
                        lhs.wrapping_div(*rhs)
                    }));
                }
                BinaryOp::LogicalAnd => {
                    return Ok(Self::Integer(i64::from(*lhs != 0 && *rhs != 0)));
                }
                BinaryOp::LogicalOr => {
                    return Ok(Self::Integer(i64::from(*lhs != 0 || *rhs != 0)));
                }
                BinaryOp::InContextOf | BinaryOp::InstanceOf => {
                    bail!("operator {op:?} requires VM context");
                }
            }
        }
        self.binary_op_slow(op, b)
    }

    fn binary_op_slow(&self, op: BinaryOp, b: &Self) -> Result<Self> {
        let boolean = |v| Ok(Self::Integer(i64::from(v)));
        match op {
            BinaryOp::LogicalAnd => boolean(self.truth()? && b.truth()?),
            BinaryOp::LogicalOr => boolean(self.truth()? || b.truth()?),
            BinaryOp::Eq => boolean(self.equal(b)),
            BinaryOp::Ne => boolean(!self.equal(b)),
            BinaryOp::StrictEq => boolean(self.strict_equal(b)),
            BinaryOp::StrictNe => boolean(!self.strict_equal(b)),
            BinaryOp::Add if matches!(self, Self::String(_)) || matches!(b, Self::String(_)) => {
                let left = self.to_tjs_string()?;
                let right = b.to_tjs_string()?;
                if left.is_empty() {
                    Ok(Self::String(right))
                } else if right.is_empty() {
                    Ok(Self::String(left))
                } else {
                    let mut units = Vec::with_capacity(left.len() + right.len());
                    units.extend_from_slice(&left);
                    units.extend_from_slice(&right);
                    Ok(Self::String(TjsString::from_units(units)))
                }
            }
            BinaryOp::Add
                if matches!((self, b), (Self::Octet(_), Self::Octet(_))) =>
            {
                let (Self::Octet(a), Self::Octet(b)) = (self, b) else {
                    unreachable!()
                };
                anyhow::ensure!(
                    a.len().saturating_add(b.len()) <= 64 << 20,
                    "octet exceeds size limit"
                );
                let mut bytes = Vec::with_capacity(a.len() + b.len());
                bytes.extend_from_slice(a);
                bytes.extend_from_slice(b);
                Ok(Self::Octet(TjsOctet::from_bytes(bytes)))
            }
            BinaryOp::Lt | BinaryOp::Gt | BinaryOp::Le | BinaryOp::Ge => {
                let order = match (self, b) {
                    (Self::String(a), Self::String(b)) => a.partial_cmp(b),
                    (Self::Integer(a), Self::Integer(b)) => a.partial_cmp(b),
                    _ => self.real()?.partial_cmp(&b.real()?),
                };
                boolean(match op {
                    BinaryOp::Lt => order.is_some_and(|o| o.is_lt()),
                    BinaryOp::Gt => order.is_some_and(|o| o.is_gt()),
                    BinaryOp::Le => order.is_some_and(|o| o.is_le()),
                    _ => order.is_some_and(|o| o.is_ge()),
                })
            }
            BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr
            | BinaryOp::Ushr
            | BinaryOp::IntDiv
            | BinaryOp::Rem => {
                let (a, b) = (self.integer()?, b.integer()?);
                let n = match op {
                    BinaryOp::BitAnd => a & b,
                    BinaryOp::BitOr => a | b,
                    BinaryOp::BitXor => a ^ b,
                    BinaryOp::Shl => a.wrapping_shl(b as u32),
                    BinaryOp::Shr => a.wrapping_shr(b as u32),
                    BinaryOp::Ushr => (a as u64).wrapping_shr(b as u32) as i64,
                    BinaryOp::IntDiv | BinaryOp::Rem => {
                        if b == 0 {
                            bail!("TJS integer division by zero");
                        }
                        if op == BinaryOp::Rem {
                            a.wrapping_rem(b)
                        } else {
                            a.wrapping_div(b)
                        }
                    }
                    _ => unreachable!(),
                };
                Ok(Self::Integer(n))
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div => {
                let (a, b) = (self.number()?, b.number()?);
                if let (Self::Integer(a), Self::Integer(b)) = (&a, &b) {
                    match op {
                        BinaryOp::Add => return Ok(Self::Integer(a.wrapping_add(*b))),
                        BinaryOp::Sub => return Ok(Self::Integer(a.wrapping_sub(*b))),
                        BinaryOp::Mul => return Ok(Self::Integer(a.wrapping_mul(*b))),
                        _ => (),
                    }
                }
                let (a, b) = (a.real()?, b.real()?);
                Ok(Self::Real(match op {
                    BinaryOp::Add => a + b,
                    BinaryOp::Sub => a - b,
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => a / b,
                    _ => unreachable!(),
                }))
            }
            BinaryOp::InContextOf | BinaryOp::InstanceOf => {
                bail!("operator {op:?} requires VM context")
            }
        }
    }
}

/// Numeric prefix conversion, as used by TJS strings rather than JS Number().
pub fn parse_number(text: &str) -> Value {
    let mut s = text;
    let negative = s.starts_with('-');
    if s.starts_with(['+', '-']) {
        s = s[1..].trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{ffff}');
    }
    let sign = if negative { -1i64 } else { 1 };
    for (word, value) in [
        ("true", Value::Integer(sign)),
        ("false", Value::Integer(0)),
        ("NaN", Value::Real(f64::NAN)),
        ("Infinity", Value::Real(f64::INFINITY * sign as f64)),
    ] {
        if let Some(rest) = s.strip_prefix(word)
            && !rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c as u32 >= 0x100)
        {
            return value;
        }
    }
    let (radix, prefix) = if s.starts_with("0x") || s.starts_with("0X") {
        (16, 2)
    } else if s.starts_with("0b") || s.starts_with("0B") {
        (2, 2)
    } else if s.len() > 1 && s.starts_with('0') && s.as_bytes()[1].is_ascii_digit() {
        (8, 1)
    } else {
        (10, 0)
    };
    if radix != 10 {
        if radix == 16 && (s.contains('.') || s.contains(['p', 'P'])) {
            let body = &s[2..];
            let (mantissa, exponent) = body.split_once(['p', 'P']).unwrap_or((body, "0"));
            let mut value = 0.0;
            let mut fraction = false;
            let mut scale = 1.0;
            let mut chars = mantissa.chars();
            let mut valid = true;
            while valid {
                if let Some(ch) = chars.next() {
                    if ch == '.' {
                        fraction = true;
                    } else if let Some(digit) = ch.to_digit(16) {
                        if fraction {
                            scale /= 16.0;
                            value += f64::from(digit) * scale;
                        } else {
                            value = value * 16.0 + f64::from(digit);
                        }
                    } else {
                        valid = false;
                    }
                } else {
                    valid = false;
                }
            }
            let exponent = exponent.parse::<i32>().unwrap_or(0).clamp(-4096, 4096);
            // Split scaling to retain subnormal values without overflowing the divisor.
            let first = exponent.clamp(-1022, 1023);
            value *= 2.0f64.powi(first);
            value *= 2.0f64.powi(exponent - first);
            return Value::Real(value * sign as f64);
        }
        let n = s[prefix..]
            .chars()
            .take_while(|c| c.is_digit(radix))
            .fold(0u64, |n, c| {
                n.wrapping_mul(radix as u64)
                    .wrapping_add(c.to_digit(radix).unwrap() as u64)
            });
        return Value::Integer((n as i64).wrapping_mul(sign));
    }
    let mut end = 0;
    let mut real = false;
    let bytes = s.as_bytes();
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        real = true;
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    if bytes.get(end).is_some_and(|c| matches!(c, b'e' | b'E')) {
        let before = end;
        end += 1;
        if bytes.get(end).is_some_and(|c| matches!(c, b'+' | b'-')) {
            end += 1;
        }
        let first = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end == first {
            end = before;
        } else {
            real = true;
        }
    }
    let s = &s[..end];
    if real {
        Value::Real(s.parse::<f64>().unwrap_or(0.0) * sign as f64)
    } else {
        let n = s.bytes().fold(0u64, |n, digit| {
            n.wrapping_mul(10).wrapping_add((digit - b'0') as u64)
        });
        Value::Integer((n as i64).wrapping_mul(sign))
    }
}

/// Target engine's %.15g formatting, including its three-digit exponent.
pub fn real_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity"
        } else {
            "+Infinity"
        }
        .into();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "+0.0"
        }
        .into();
    }
    let formatted = format!("{:.14e}", value.abs());
    let (mantissa, exponent) = formatted.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if !(-4..15).contains(&exponent) {
        return format!(
            "{sign}{}e{}{exponent:03}",
            mantissa.trim_end_matches('0').trim_end_matches('.'),
            if exponent < 0 { "-" } else { "+" },
            exponent = exponent.abs()
        );
    }
    let digits = mantissa.replace('.', "");
    let mut body = if exponent < 0 {
        format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize))
    } else {
        let split = exponent as usize + 1;
        format!("{}.{}", &digits[..split], &digits[split..])
    };
    while body.ends_with('0') {
        body.pop();
    }
    if body.ends_with('.') {
        body.pop();
    }
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tjs_coercions() {
        assert!(!Value::string("hello").truth().unwrap());
        assert!(!Value::string("0.5").truth().unwrap());
        assert!(Value::string("2tail").truth().unwrap());
        assert_eq!(Value::string("0xff").integer().unwrap(), 255);
        assert!(!Value::string("01").equal(&Value::Integer(1)));
        assert!(Value::Void.equal(&Value::Integer(0)));
        assert!(Value::Void.equal(&Value::string("")));
        assert!(!Value::Integer(1).strict_equal(&Value::Real(1.0)));
        assert_eq!(
            Value::Integer(3).binary("/", &Value::Integer(2)).unwrap(),
            Value::Real(1.5)
        );
        assert!(Value::Integer(1).binary("%", &Value::Integer(0)).is_err());
    }
    #[test]
    fn utf16_not_utf8() {
        let Value::String(s) = Value::string("a😀") else {
            panic!()
        };
        assert_eq!(s.len(), 3);
        assert_eq!(
            Value::from_utf16(vec![0xd800])
                .binary("+", &Value::string("x"))
                .unwrap(),
            Value::from_utf16(vec![0xd800, 120])
        );
    }
    #[test]
    fn integers_preserve_all_bits() {
        let low = Value::Integer(9_007_199_254_740_992);
        let high = Value::Integer(9_007_199_254_740_993);
        assert!(!low.equal(&high));
        assert_eq!(low.binary("<", &high).unwrap(), Value::Integer(1));
        assert_eq!(parse_number("18446744073709551617"), Value::Integer(1));
        assert_eq!(parse_number("- 18446744073709551617"), Value::Integer(-1));
        assert!(!Value::from_utf16(vec![0xd800]).equal(&Value::from_utf16(vec![0xd801])));
    }
}
