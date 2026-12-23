//! Framing and bounded coding of the cached operation table.
//!
//! The table is framed rather than encoded as one `bincode` value, so each
//! record is decoded from its own bounded slice:
//!
//! ```text
//! meta_len (u32 LE) | meta | op_count (u32 LE) | [ op_len (u32 LE) | op ]*
//! ```
//!
//! Every length is checked against its limit and against the bytes that
//! remain before anything is decoded. What enforces the memory bound:
//!
//! - the file never exceeds [`super::cache::MAX_CACHE_FILE_BYTES`];
//! - the table's `Vec` is charged before it is reserved, and its length is
//!   capped by [`MAX_CACHED_OPS`] and by what the remaining bytes could encode;
//! - accepted operations are charged against [`MAX_DECODED_BYTES`], with
//!   containers at worst-case capacity ([`CONTAINER_SLACK`]);
//! - each record is confined to [`MAX_OP_RECORD_BYTES`] and decoded with its
//!   own byte budget.
//!
//! serde's `Vec` still reserves up to 1 MiB for a container that lies about
//! its length, regardless of bincode's budget, so a few such reservations
//! can be live at once. A new IR container must be charged in
//! [`footprint_of`] and given a lie in `crates/otl/tests/memory_bounds.rs`,
//! which measures the real peaks.
//!
//! [`encode_table`] refuses to write anything [`decode_ops`] would refuse
//! to read.

use std::mem::size_of;

use engine::ir::{FieldSpec, OpSpec, ParamSpec};

use super::cache::CacheMeta;

/// Hard ceiling on the number of operations a cache may declare. A byte
/// limit alone does not bound a decoded table: a minimal `OpSpec` encodes to
/// six bytes and occupies over a hundred once decoded.
pub const MAX_CACHED_OPS: usize = 8192;

/// Ceiling on the total decoded footprint of the operation table, checked
/// after every record.
pub const MAX_DECODED_BYTES: usize = 4 * 1024 * 1024;

/// Ceiling on one encoded operation record, which bounds nested-container
/// amplification.
pub const MAX_OP_RECORD_BYTES: usize = 32 * 1024;

/// Ceiling on the encoded provenance record, which holds a handful of
/// short strings.
pub const MAX_META_RECORD_BYTES: usize = 4 * 1024;

/// Width of a framing length field.
const LEN_BYTES: usize = 4;

/// Fewest bytes one framed operation can possibly occupy: the length field
/// plus four zero-length strings, a body-mode discriminant and an empty
/// parameter list.
const MIN_FRAMED_OP_BYTES: usize = LEN_BYTES + 6;

/// Multiplier applied to container sizes when charging the footprint
/// budget: a doubling `Vec` can hold twice the capacity its length implies.
const CONTAINER_SLACK: usize = 2;

/// Why a table could not be framed, decoded, or accepted. Each resource
/// limit is its own variant because each has its own remedy.
#[derive(Debug, thiserror::Error)]
#[error("{}", self.reason())]
pub enum TableError {
    /// The framing itself is wrong: truncated, a length that cannot fit,
    /// or bytes left over.
    Framing(String),
    /// A record's bytes are not a value this build understands.
    Decode(String),
    /// More operations than [`MAX_CACHED_OPS`].
    TooManyOperations { count: usize, limit: usize },
    /// One operation's encoded record exceeds [`MAX_OP_RECORD_BYTES`].
    OperationTooLarge {
        /// Position in the table (0-based). The only identifier available
        /// while decoding.
        index: usize,
        /// The operation's name, known when encoding a validated table.
        name: Option<String>,
        /// Bytes the record came to.
        bytes: usize,
        /// The limit it exceeded.
        limit: usize,
    },
    /// The table decodes to more memory than [`MAX_DECODED_BYTES`].
    TooMuchMemory { footprint: usize, limit: usize },
}

impl TableError {
    /// One sentence naming the cause and the actual numbers.
    pub fn reason(&self) -> String {
        match self {
            Self::Framing(reason) => reason.clone(),
            Self::Decode(reason) => format!("a record could not be decoded ({reason})"),
            Self::TooManyOperations { count, limit } => format!(
                "it declares {count} operations, more than the {limit} the cache format allows"
            ),
            Self::OperationTooLarge {
                index,
                name,
                bytes,
                limit,
            } => {
                let which = match name {
                    Some(name) => format!("operation {name:?}"),
                    None => format!("operation #{index}"),
                };
                format!(
                    "{which} encodes to {bytes} bytes, more than the {limit} the cache \
                     format allows for one operation (too many parameters or \
                     enumerated values)"
                )
            }
            Self::TooMuchMemory { footprint, limit } => format!(
                "its operations would occupy about {footprint} bytes in memory, more \
                 than the {limit} the cache format allows"
            ),
        }
    }
}

impl TableError {
    /// What the user can do about it.
    pub fn remedy(&self) -> &'static str {
        match self {
            Self::Framing(_) | Self::Decode(_) => {
                "run `otl spec sync` to rebuild the cache, or `otl spec reset` to drop it"
            }
            Self::TooManyOperations { .. } => {
                "check that --url or --spec points at the intended document; a real \
                 API has far fewer operations than this, and a legitimately huge one \
                 has to be cut down to the operations you need"
            }
            Self::OperationTooLarge { .. } => {
                "one operation carries more parameters or enumerated values than the \
                 cache format holds; check the document, or remove that operation \
                 from it"
            }
            Self::TooMuchMemory { .. } => {
                "the document is too large to keep in the cache; check that --url or \
                 --spec points at the intended document, or cut it down to the \
                 operations you need"
            }
        }
    }
}

/// How much bincode's own byte budget may exceed a record's size cap.
///
/// The budget counts consumed bytes plus the decoder's container claims, so
/// a legitimate record at the cap needs more than its own size. It stays a
/// small multiple so a forged container length is still refused.
const RECORD_BUDGET_FACTOR: usize = 4;

/// Bincode configuration for an operation record.
fn op_record_config() -> impl bincode::config::Config {
    bincode::config::standard().with_limit::<{ MAX_OP_RECORD_BYTES * RECORD_BUDGET_FACTOR }>()
}

/// Bincode configuration for the provenance record.
fn meta_record_config() -> impl bincode::config::Config {
    bincode::config::standard().with_limit::<{ MAX_META_RECORD_BYTES * RECORD_BUDGET_FACTOR }>()
}

/// Frame a table into the body of a cache file. Applies every rule
/// [`decode_ops`] applies, so a written table can always be read back.
pub(super) fn encode_table(meta: &CacheMeta, ops: &[OpSpec]) -> Result<Vec<u8>, TableError> {
    check_table(ops)?;
    let mut body = Vec::new();
    let meta_record = encode_record(meta, meta_record_config())?;
    if meta_record.len() > MAX_META_RECORD_BYTES {
        return Err(TableError::Framing(format!(
            "the provenance record encodes to {} bytes, over its {MAX_META_RECORD_BYTES} \
             byte limit",
            meta_record.len()
        )));
    }
    push_record(&mut body, &meta_record);
    push_len(&mut body, ops.len());
    for (index, op) in ops.iter().enumerate() {
        let record = encode_record(op, op_record_config())?;
        if record.len() > MAX_OP_RECORD_BYTES {
            return Err(TableError::OperationTooLarge {
                index,
                name: Some(op.name.to_string()),
                bytes: record.len(),
                limit: MAX_OP_RECORD_BYTES,
            });
        }
        push_record(&mut body, &record);
    }
    Ok(body)
}

/// The rules that do not depend on the encoding: how many operations, and
/// how much memory they come to.
pub(super) fn check_table(ops: &[OpSpec]) -> Result<(), TableError> {
    if ops.len() > MAX_CACHED_OPS {
        return Err(TableError::TooManyOperations {
            count: ops.len(),
            limit: MAX_CACHED_OPS,
        });
    }
    // Same accounting as the decoder, the table's own Vec included.
    let footprint = ops.iter().fold(
        ops.len().saturating_mul(size_of::<OpSpec>()),
        |total, op| total.saturating_add(footprint_of(op)),
    );
    if footprint > MAX_DECODED_BYTES {
        return Err(TableError::TooMuchMemory {
            footprint,
            limit: MAX_DECODED_BYTES,
        });
    }
    Ok(())
}

/// Decode the provenance record of a framed table, returning it and the
/// cursor just after it.
///
/// Operation records are positional `bincode`, so a table written for
/// another `IR_SCHEMA_VERSION` can misdecode. The caller checks the version
/// in this record before calling [`decode_ops`]
/// (`crates/otl/tests/ir_upgrade.rs` drives that order).
pub(super) fn decode_meta(body: &[u8]) -> Result<(CacheMeta, usize), TableError> {
    let mut cursor = 0usize;
    let meta_record = take_record(body, &mut cursor, MAX_META_RECORD_BYTES)?;
    let meta: CacheMeta = decode_record(meta_record, meta_record_config())?;
    Ok((meta, cursor))
}

/// Decode the operation records that follow the provenance record.
pub(super) fn decode_ops(body: &[u8], mut cursor: usize) -> Result<Vec<OpSpec>, TableError> {
    let count = take_len(body, &mut cursor)?;
    let mut footprint = check_declared_count(count, body.len().saturating_sub(cursor))?;
    let mut ops: Vec<OpSpec> = Vec::with_capacity(count);
    for index in 0..count {
        let record = take_op_record(body, &mut cursor, index)?;
        let op: OpSpec = decode_record(record, op_record_config())?;
        footprint = footprint.saturating_add(footprint_of(&op));
        if footprint > MAX_DECODED_BYTES {
            return Err(TableError::TooMuchMemory {
                footprint,
                limit: MAX_DECODED_BYTES,
            });
        }
        ops.push(op);
    }
    if cursor != body.len() {
        return Err(TableError::Framing(format!(
            "it carries {} unexpected trailing bytes",
            body.len() - cursor
        )));
    }
    Ok(ops)
}

/// Vet a declared operation count before anything is reserved for it, and
/// return what reserving it will cost. Refuses a count over the format
/// limit, over what the remaining bytes could encode, or over the memory
/// budget for the table's own `Vec`.
fn check_declared_count(count: usize, remaining: usize) -> Result<usize, TableError> {
    if count > MAX_CACHED_OPS {
        return Err(TableError::TooManyOperations {
            count,
            limit: MAX_CACHED_OPS,
        });
    }
    if count > remaining / MIN_FRAMED_OP_BYTES {
        return Err(TableError::Framing(format!(
            "it declares {count} operations but only {remaining} bytes follow"
        )));
    }
    let footprint = count.saturating_mul(size_of::<OpSpec>());
    if footprint > MAX_DECODED_BYTES {
        return Err(TableError::TooMuchMemory {
            footprint,
            limit: MAX_DECODED_BYTES,
        });
    }
    Ok(footprint)
}

/// Approximate heap footprint of one decoded operation, with containers
/// charged at worst-case capacity ([`CONTAINER_SLACK`]).
fn footprint_of(op: &OpSpec) -> usize {
    let text = op.name.len() + op.path.len() + op.summary.len() + op.content_type.len();
    let params: usize = op.params.iter().map(footprint_of_param).sum();
    let fields: usize = op
        .response_fields
        .iter()
        .map(|field| field.name.len() + field.format.len())
        .sum();
    text + CONTAINER_SLACK * (op.params.len() * size_of::<ParamSpec>())
        + params
        + CONTAINER_SLACK * (op.response_fields.len() * size_of::<FieldSpec>())
        + fields
}

fn footprint_of_param(param: &ParamSpec) -> usize {
    let values: usize = param.enum_values.iter().map(|value| value.len()).sum();
    param.name.len()
        + param.format.len()
        + values
        + CONTAINER_SLACK * (param.enum_values.len() * size_of::<std::borrow::Cow<'static, str>>())
}

/// Encode one record. The caller checks its size, since it knows which
/// record this is.
fn encode_record<T: serde::Serialize>(
    value: &T,
    config: impl bincode::config::Config,
) -> Result<Vec<u8>, TableError> {
    bincode::serde::encode_to_vec(value, config)
        .map_err(|error| TableError::Decode(error.to_string()))
}

/// Decode one record from exactly its own bytes.
fn decode_record<T: serde::de::DeserializeOwned>(
    record: &[u8],
    config: impl bincode::config::Config,
) -> Result<T, TableError> {
    let (value, consumed) = bincode::serde::decode_from_slice::<T, _>(record, config)
        .map_err(|error| TableError::Decode(error.to_string()))?;
    if consumed != record.len() {
        return Err(TableError::Framing(format!(
            "a record carries {} unexpected trailing bytes",
            record.len() - consumed
        )));
    }
    Ok(value)
}

fn push_len(body: &mut Vec<u8>, value: usize) {
    // Every length written here has already been bounded well below u32.
    let narrowed = u32::try_from(value).unwrap_or(u32::MAX);
    body.extend_from_slice(&narrowed.to_le_bytes());
}

fn push_record(body: &mut Vec<u8>, record: &[u8]) {
    push_len(body, record.len());
    body.extend_from_slice(record);
}

/// Read a length field, advancing the cursor.
fn take_len(body: &[u8], cursor: &mut usize) -> Result<usize, TableError> {
    let end = cursor
        .checked_add(LEN_BYTES)
        .ok_or_else(|| TableError::Framing("its framing overflows".to_string()))?;
    let bytes = body
        .get(*cursor..end)
        .ok_or_else(|| TableError::Framing("it is truncated inside a length field".to_string()))?;
    let mut field = [0u8; LEN_BYTES];
    field.copy_from_slice(bytes);
    *cursor = end;
    Ok(u32::from_le_bytes(field) as usize)
}

/// Read one operation record, reporting an over-long one as
/// `TableError::OperationTooLarge` rather than a framing error.
fn take_op_record<'a>(
    body: &'a [u8],
    cursor: &mut usize,
    index: usize,
) -> Result<&'a [u8], TableError> {
    let mut probe = *cursor;
    let declared = take_len(body, &mut probe)?;
    if declared > MAX_OP_RECORD_BYTES {
        return Err(TableError::OperationTooLarge {
            index,
            name: None,
            bytes: declared,
            limit: MAX_OP_RECORD_BYTES,
        });
    }
    take_record(body, cursor, MAX_OP_RECORD_BYTES)
}

/// Read a length-prefixed record, advancing the cursor. The length is
/// checked against its limit and the bytes that remain.
fn take_record<'a>(
    body: &'a [u8],
    cursor: &mut usize,
    limit: usize,
) -> Result<&'a [u8], TableError> {
    let len = take_len(body, cursor)?;
    if len > limit {
        return Err(TableError::Framing(format!(
            "a record declares {len} bytes, over its {limit} byte limit"
        )));
    }
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| TableError::Framing("its framing overflows".to_string()))?;
    let record = body
        .get(*cursor..end)
        .ok_or_else(|| TableError::Framing("it is truncated inside a record".to_string()))?;
    *cursor = end;
    Ok(record)
}
