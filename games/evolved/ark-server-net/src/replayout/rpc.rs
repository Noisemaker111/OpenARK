use super::*;

/// RPC direction derived from `EFunctionFlags`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcDirection {
    Server,
    Client,
    NetMulticast,
}

/// One RPC function entry in [`ClassNetCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcFunctionDef {
    pub name: String,
    pub flags: u32,
    pub params: Vec<(String, PropType)>,
}

impl RpcFunctionDef {
    pub fn is_reliable(&self) -> bool {
        (self.flags & func_flags::NET_RELIABLE) != 0
    }

    pub fn direction(&self) -> RpcDirection {
        if (self.flags & func_flags::NET_SERVER) != 0 {
            RpcDirection::Server
        } else if (self.flags & func_flags::NET_MULTICAST) != 0 {
            RpcDirection::NetMulticast
        } else {
            RpcDirection::Client
        }
    }
}

/// Stable `FieldNetIndex` table for a class's networked RPCs (`FClassNetCache`, `0x01f87200`).
#[derive(Clone, Debug)]
pub struct ClassNetCache {
    pub class_name: String,
    pub fields_base: u32,
    /// Stock `FClassNetCache::GetMaxIndex()` (`FieldsBase + Fields.Num()`).
    pub max_field_index: u32,
    /// Deterministic UE 4.5 `FClassNetCache::GetChecksum()` fingerprint.
    pub checksum: u32,
    pub functions: Vec<RpcFunctionDef>,
    by_name: HashMap<String, u32>,
    by_index: HashMap<u32, usize>,
}

/// Computes a deterministic CRC32-style checksum over a class's `FClassNetCache` field table.
pub fn compute_class_net_cache_checksum(
    class_name: &str,
    fields_base: u32,
    max_field_index: u32,
    entries: &[(u32, &str, u32)],
) -> u32 {
    fn mix_u32(h: &mut u32, v: u32) {
        for b in v.to_le_bytes() {
            *h ^= u32::from(b);
            *h = h.wrapping_mul(0x0100_0193);
        }
    }
    let mut h: u32 = 0x811C_9DC5;
    for &b in class_name.as_bytes() {
        h ^= u32::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0100_0193);
    }
    mix_u32(&mut h, fields_base);
    mix_u32(&mut h, max_field_index);
    for &(idx, name, flags) in entries {
        mix_u32(&mut h, idx);
        for &b in name.as_bytes() {
            h ^= u32::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(0x0100_0193);
        }
        mix_u32(&mut h, flags);
    }
    h
}

impl ClassNetCache {
    pub fn new(class_name: impl Into<String>, fields_base: u32, functions: Vec<RpcFunctionDef>) -> Self {
        let class_name = class_name.into();
        let max_field_index = fields_base + functions.len() as u32;
        let mut by_name = HashMap::with_capacity(functions.len());
        let mut by_index = HashMap::with_capacity(functions.len());
        let mut fp_entries = Vec::with_capacity(functions.len());
        for (i, f) in functions.iter().enumerate() {
            let idx = fields_base + i as u32;
            by_name.insert(f.name.clone(), idx);
            by_index.insert(idx, i);
            fp_entries.push((idx, f.name.as_str(), f.flags));
        }
        let checksum =
            compute_class_net_cache_checksum(&class_name, fields_base, max_field_index, &fp_entries);
        Self {
            class_name,
            fields_base,
            max_field_index,
            checksum,
            functions,
            by_name,
            by_index,
        }
    }

    /// Constructs a [`ClassNetCache`] using exact stock UE 4.5 `FClassNetCache` `FieldNetIndex`
    /// numbers (including inherited superclass RPC indices) and `GetMaxIndex()`.
    pub fn with_stock_indices(
        class_name: impl Into<String>,
        fields_base: u32,
        max_field_index: u32,
        entries: Vec<(u32, RpcFunctionDef)>,
    ) -> Self {
        let class_name = class_name.into();
        let mut functions = Vec::with_capacity(entries.len());
        let mut by_name = HashMap::with_capacity(entries.len());
        let mut by_index = HashMap::with_capacity(entries.len());
        let mut fp_entries = Vec::with_capacity(entries.len());
        for (field_idx, def) in entries {
            let slot = functions.len();
            by_name.insert(def.name.clone(), field_idx);
            by_index.insert(field_idx, slot);
            functions.push(def);
        }
        for (slot, def) in functions.iter().enumerate() {
            if let Some(&idx) = by_name.get(&def.name) {
                fp_entries.push((idx, def.name.as_str(), def.flags));
            }
            let _ = slot;
        }
        fp_entries.sort_unstable_by_key(|&(idx, _, _)| idx);
        let checksum =
            compute_class_net_cache_checksum(&class_name, fields_base, max_field_index, &fp_entries);
        Self {
            class_name,
            fields_base,
            max_field_index,
            checksum,
            functions,
            by_name,
            by_index,
        }
    }

    /// Upper bound passed to `WriteIntWrapped(field_net_index, max_index)` (`0x025f9cdd`),
    /// equal to stock `FClassNetCache::GetMaxIndex() + 1`.
    pub fn max_index(&self) -> u32 {
        self.max_field_index + 1
    }

    /// Stock `FClassNetCache::GetMaxIndex()` (`FieldsBase + FieldCount`).
    pub fn max_field_index(&self) -> u32 {
        self.max_field_index
    }

    /// Deterministic checksum (`FClassNetCache::GetChecksum()`).
    pub fn checksum(&self) -> u32 {
        self.checksum
    }

    pub fn index_of(&self, name: &str) -> Option<u32> {
        self.by_name.get(name).copied()
    }

    pub fn get_by_index(&self, field_net_index: u32) -> Option<&RpcFunctionDef> {
        let &slot = self.by_index.get(&field_net_index)?;
        self.functions.get(slot)
    }

    /// Registers an additional RPC name alias pointing to an existing `field_net_index`
    /// (or appends a new index if not already present).
    pub fn add_alias_or_rpc(&mut self, alias_name: impl Into<String>, target_idx: u32, def: RpcFunctionDef) {
        let alias = alias_name.into();
        if let Some(&slot) = self.by_index.get(&target_idx) {
            self.by_name.insert(alias, target_idx);
            let _ = slot;
        } else {
            let slot = self.functions.len();
            self.by_name.insert(alias, target_idx);
            self.by_index.insert(target_idx, slot);
            self.functions.push(def);
            if target_idx >= self.max_field_index {
                self.max_field_index = target_idx + 1;
            }
        }
    }

    /// Encodes an RPC invocation block matching `InternalProcessRemoteFunction` (`0x025f9cd2`) +
    /// `FRepLayout::SendPropertiesForRPC` (`0x02666540`).
    pub fn encode_rpc(
        &self,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(bool, BitWriter), String> {
        let field_idx = self
            .index_of(func_name)
            .ok_or_else(|| format!("RPC {func_name} not found in ClassNetCache {}", self.class_name))?;
        let def = self.get_by_index(field_idx).unwrap();
        if args.len() != def.params.len() {
            return Err(format!(
                "RPC {func_name}: expected {} params, got {}",
                def.params.len(),
                args.len()
            ));
        }

        // Encode parameter stream (`FRepLayout::SendPropertiesForRPC`, `0x02666540`).
        // Stage 142: reject empty-field struct params up front — default elision
        // would otherwise skip `write_prop_value` and hide the missing schema.
        for ((pname, pty), _) in def.params.iter().zip(args.iter()) {
            if let Some(bad) = pty.empty_struct_name() {
                return Err(format!(
                    "RPC {func_name} param {pname}: struct '{bad}' has no schema fields \
                     (would silently write 0 bits); add it to gen_layouts::resolve_struct_type"
                ));
            }
        }
        let mut param_bits = BitWriter::new();
        for ((_, pty), val) in def.params.iter().zip(args.iter()) {
            if pty.is_bool() {
                // `BoolProperty` skips the non-default prefix bit (`0x026665aa`).
                write_prop_value(&mut param_bits, pty, val, pm, cache)?;
            } else {
                let non_default = !val.net_eq(&pty.default_value());
                param_bits.write_bit(non_default);
                if non_default {
                    write_prop_value(&mut param_bits, pty, val, pm, cache)?;
                }
            }
        }

        // Wrap in `FieldNetIndex` + `SerializeIntPacked(param_bits.num_bits)` + `param_bits`.
        let mut out = BitWriter::new();
        out.write_int_wrapped(field_idx, self.max_index());
        out.write_int_packed(param_bits.num_bits() as u32);
        out.write_bitwriter(&param_bits);
        Ok((def.is_reliable(), out))
    }

    /// Inspect the retained start of a failed ClientAddActorItem block.
    /// Validate the original frame size even if only a snippet was logged.
    pub fn inspect_item_prefix(&self, snippet: &[u8], bytes: usize) -> Option<(NetworkGuid, ItemPrefix)> {
        let mut r = BitReader::new(snippet, snippet.len().checked_mul(8)?).ok()?;
        let index = r.read_int_wrapped(self.max_index()).ok()?;
        if index != self.index_of("ClientAddActorItem")? || snippet.len() > bytes {
            return None;
        }
        let bits = r.read_int_packed().ok()? as usize;
        let end = r.pos().checked_add(bits)?;
        if end.div_ceil(8) != bytes || !r.read_bit().ok()? {
            return None;
        }
        let pm = PackageMapClient::new();
        let inventory = pm.read_object_ref(&mut r).ok()?;
        if inventory.0 <= 1 || !r.read_bit().ok()? || !pm.read_object_ref(&mut r).ok()?.is_static() {
            return None;
        }
        let prefix = ItemPrefix::read(&mut r).ok()?;
        (r.pos() + 2 < end && (prefix.item_id1 != 0 || prefix.item_id2 != 0)).then_some((inventory, prefix))
    }

    /// Decodes an RPC invocation block (`ReceivePropertiesForRPC`, `0x02666670`).
    pub fn decode_rpc(
        &self,
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<DecodedRpc, String> {
        self.decode_rpc_framed(r, pm, cache, false)
    }

    pub(crate) fn decode_rpc_framed(
        &self,
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
        strict: bool,
    ) -> Result<DecodedRpc, String> {
        let field_idx = r.read_int_wrapped(self.max_index())?;
        let def = self
            .get_by_index(field_idx)
            .ok_or_else(|| format!("unknown RPC field_net_index {field_idx} in {}", self.class_name))?;
        let param_bit_len = r.read_int_packed()? as usize;
        let raw_params = r.read_bits(param_bit_len)?;
        let mut pr = BitReader::new(&raw_params, param_bit_len)?;

        let mut args = Vec::with_capacity(def.params.len());
        for (index, (_, pty)) in def.params.iter().enumerate() {
            if pty.is_bool() || pr.read_bit()? {
                let rest = &def.params[index+1..];
                if matches!(pty, PropType::ItemNetInfo) && def.direction() == RpcDirection::Client
                    && pm.capture_inline.get_mut().is_some() && rest.iter().all(|(_,ty)| ty.is_bool())
                {
                    let item = ItemNetInfo::read_framed(&mut pr, pm, rest.len())?;
                    args.push(PropValue::ItemNetInfo(Box::new(item)));
                } else {
                    args.push(read_prop_value(&mut pr, pty, pm, cache).map_err(|e| format!("{}: {e}", def.name))?);
                }
            } else {
                args.push(pty.default_value());
            }
        }
        if strict && (pr.bits_left() != 0 || r.bits_left() != 0) {
            return Err(format!("{}: trailing recorded RPC data", def.name));
        }
        Ok(DecodedRpc {
            function_name: def.name.clone(),
            field_net_index: field_idx,
            reliable: def.is_reliable(),
            direction: def.direction(),
            args,
        })
    }
}

/// Decoded RPC ready for dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedRpc {
    pub function_name: String,
    pub field_net_index: u32,
    pub reliable: bool,
    pub direction: RpcDirection,
    pub args: Vec<PropValue>,
}

/// Context passed to registered RPC handlers.
#[derive(Clone, Debug)]
pub struct RpcContext {
    pub connection_id: u32,
    pub actor_guid: NetworkGuid,
    pub target_guid: NetworkGuid,
}

type RpcHandler = Arc<dyn Fn(&RpcContext, &[PropValue]) -> Result<(), String> + Send + Sync>;

/// Dispatches decoded RPCs by `(class_name, function_name)` to native server callbacks.
#[derive(Default)]
pub struct RpcRouter {
    handlers: HashMap<(String, String), RpcHandler>,
}

impl RpcRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<F>(&mut self, class_name: impl Into<String>, func_name: impl Into<String>, f: F)
    where
        F: Fn(&RpcContext, &[PropValue]) -> Result<(), String> + Send + Sync + 'static,
    {
        self.handlers.insert((class_name.into(), func_name.into()), Arc::new(f));
    }

    pub fn dispatch(
        &self,
        class_name: &str,
        ctx: &RpcContext,
        rpc: &DecodedRpc,
    ) -> Result<bool, String> {
        let func_name = rpc.function_name.clone();
        let run = |name: &str| -> Option<Result<(), String>> {
            self.handlers
                .get(&(name.to_string(), func_name.clone()))
                .map(|h| h(ctx, &rpc.args))
        };
        if let Some(res) = run(class_name) {
            res?;
            return Ok(true);
        }

        // Walk the stock `gen_layouts` `super_class` chain (handles subclass names such as
        // `ShooterWeapon_Melee` falling back to the `ShooterWeapon` handler).
        let mut guard = 0usize;
        let mut cur = crate::gen_layouts::find_gen_class(class_name).and_then(|c| c.super_class);
        while let Some(parent) = cur {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(spec) = crate::gen_layouts::find_gen_class(parent) else {
                break;
            };
            if spec.short_name != class_name
                && let Some(res) = run(spec.short_name)
            {
                res?;
                return Ok(true);
            }
            cur = spec.super_class;
        }

        // Blueprint subclasses (`WeapFists_C`, ...) are not in `gen_layouts`; fall back to
        // their native root class handler.
        for candidate in blueprint_parent_candidates(class_name) {
            if let Some(res) = run(candidate) {
                res?;
                return Ok(true);
            }
            // Continue up the candidate's own native super chain.
            let mut cur = crate::gen_layouts::find_gen_class(candidate).and_then(|c| c.super_class);
            let mut hops = 0usize;
            while let Some(parent) = cur {
                hops += 1;
                if hops > 64 {
                    break;
                }
                let Some(spec) = crate::gen_layouts::find_gen_class(parent) else {
                    break;
                };
                if let Some(res) = run(spec.short_name) {
                    res?;
                    return Ok(true);
                }
                cur = spec.super_class;
            }
        }
        Ok(false)
    }
}
