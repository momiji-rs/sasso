//! The order `meta.module-variables/-functions/-mixins` lists a user module's
//! members in (#209).
//!
//! The member tables themselves are `HashMap`s, which is what the lookups on
//! the hot path want and which has no order to report.
//!
//! - When a module has no dynamic declaration-ordering constructs (no Sass
//!   `@import`, no `!global`, no `@use ... as *`), its own public member order
//!   is completely determined by its top-level AST statements. We skip
//!   recording during evaluation altogether. Under [`crate::arena::ScopedAlloc`]
//!   (where freeing the AST is a no-op anyway), we simply move the parsed
//!   `Box<[Stmt]>` into [`OwnOrder::Static`] at zero cost; under the default
//!   system allocator, we extract compact name buffers once and drop the AST
//!   immediately so peak RSS stays flat.
//! - Otherwise, an [`OrderRecorder`] tracks declarations as they run, and
//!   top-level `@import`s of forwarding files record their events lazily in
//!   [`ImportedForwards`] rather than forcing key computation during evaluation.
//!
//! The combination ports dart's map views (`_EnvironmentModule._memberMap`,
//! `MergedMapView`, `ForwardedModuleView`, `ShadowedModuleView`) rather than a
//! rule of thumb, because their composition is observable: read against and
//! measured with dart-sass 1.104.1 on 2026-12-24.

use super::*;
use crate::ast::ForwardMember;
use crate::fxhash::FxHashSet;

/// One `T` per kind of member.
#[derive(Default, Clone)]
pub(super) struct PerKind<T> {
    vars: T,
    functions: T,
    mixins: T,
}

impl<T> PerKind<T> {
    fn of(&self, kind: MemberKind) -> &T {
        match kind {
            MemberKind::Variable => &self.vars,
            MemberKind::Function => &self.functions,
            MemberKind::Mixin => &self.mixins,
        }
    }

    fn of_mut(&mut self, kind: MemberKind) -> &mut T {
        match kind {
            MemberKind::Variable => &mut self.vars,
            MemberKind::Function => &mut self.functions,
            MemberKind::Mixin => &mut self.mixins,
        }
    }
}

/// Member names of each kind, canonical (dashed).
type MemberNames = PerKind<Vec<Rc<str>>>;

/// Member names stored end to end in one buffer with 32-bit end offsets.
#[derive(Default)]
pub(super) struct DeclaredNames {
    text: String,
    /// Where each name ends in `text`.
    ends: Vec<u32>,
}

impl DeclaredNames {
    fn with_capacity(text_bytes: usize, count: usize) -> Self {
        DeclaredNames {
            text: String::with_capacity(text_bytes),
            ends: Vec::with_capacity(count),
        }
    }

    #[inline]
    fn push(&mut self, name: &str) {
        self.text.push_str(name);
        let end = u32::try_from(self.text.len()).expect("module member names exceed 4 GiB");
        self.ends.push(end);
    }

    #[inline]
    fn len(&self) -> usize {
        self.ends.len()
    }

    fn iter(&self) -> impl Iterator<Item = &str> {
        let mut start = 0usize;
        self.ends.iter().map(move |&end| {
            let end = end as usize;
            let name = &self.text[start..end];
            start = end;
            name
        })
    }
}

const KINDS: [MemberKind; 3] = [MemberKind::Variable, MemberKind::Function, MemberKind::Mixin];

/// The declarations of a dynamic module being evaluated, in the order they ran.
pub(super) struct OrderRecorder {
    /// The module's global scope. A callable or `@content` block of another
    /// module runs in that module's scopes, and its `!global` writes are not
    /// this module's declarations.
    scope: Scope,
    /// Public declarations as written (canonical for functions/mixins and
    /// parsed variables; normalized when listed).
    pub(super) names: PerKind<DeclaredNames>,
    /// Public `!global` variables whose null slot exists already but which
    /// nothing has assigned. dart has no slot: it declares such a variable
    /// when assigned, or as null once the stylesheet that mentions it ends.
    unset: FxHashSet<String>,
    /// Public functions / mixins put into the module's global table by a
    /// top-level `@import` of a forwarding file and not yet redeclared by the
    /// module itself. Allows O(1) detection on subsequent redeclarations.
    taken_fns: FxHashSet<String>,
    taken_mixins: FxHashSet<String>,
}

impl OrderRecorder {
    pub(super) fn new(scope: &Scope) -> Self {
        OrderRecorder {
            scope: Rc::clone(scope),
            names: PerKind::default(),
            unset: FxHashSet::default(),
            taken_fns: FxHashSet::default(),
            taken_mixins: FxHashSet::default(),
        }
    }

    #[inline]
    pub(super) fn record_var(&mut self, name: &str, new: bool) {
        if is_private_member(name) {
            return;
        }
        if new || (!self.unset.is_empty() && self.unset.remove(name)) {
            self.names.vars.push(name);
        }
    }

    #[inline]
    pub(super) fn record_callable_new(&mut self, kind: MemberKind, name: &str) {
        if !is_private_member(name) {
            self.names.of_mut(kind).push(name);
        }
    }

    #[inline]
    pub(super) fn record_callable_existing(&mut self, kind: MemberKind, name: &str) {
        let taken = match kind {
            MemberKind::Function => &mut self.taken_fns,
            MemberKind::Mixin => &mut self.taken_mixins,
            MemberKind::Variable => return,
        };
        if !taken.is_empty() && !is_private_member(name) && taken.remove(name) {
            self.names.of_mut(kind).push(name);
        }
    }

    #[inline]
    pub(super) fn note_imported_forwarded_callable(&mut self, kind: MemberKind, name: &str) {
        if is_private_member(name) {
            return;
        }
        match kind {
            MemberKind::Function => {
                self.taken_fns.insert(name.to_owned());
            }
            MemberKind::Mixin => {
                self.taken_mixins.insert(name.to_owned());
            }
            MemberKind::Variable => {}
        }
    }

    #[inline]
    fn own_lens(&self) -> PerKind<usize> {
        PerKind {
            vars: self.names.vars.len(),
            functions: self.names.functions.len(),
            mixins: self.names.mixins.len(),
        }
    }
}

/// Optional prefix/filter/shadowing metadata for a [`ForwardView`], boxed so
/// plain `@forward "mod";` views stay 16 bytes.
#[derive(Clone, Default)]
struct ForwardFilterView {
    /// Canonical, like every name here.
    prefix: Option<String>,
    show: Option<MemberNames>,
    hide: MemberNames,
    /// Names a later `@import` of a forwarding file took over (dart's
    /// `ShadowedModuleView`).
    shadowed: MemberNames,
}

/// One `@forward`, as the member listing sees it.
#[derive(Clone)]
pub(super) struct ForwardView {
    module: Rc<Module>,
    filters: Option<Box<ForwardFilterView>>,
}

/// Split a `show`/`hide` list by member kind, keeping its order.
fn clause_names(list: &[ForwardMember]) -> MemberNames {
    let mut names = MemberNames::default();
    for member in list {
        match member {
            ForwardMember::Var(n) => names.vars.push(Rc::from(normalize_var_name(n).as_ref())),
            ForwardMember::Name(n) => {
                let n: Rc<str> = Rc::from(normalize_var_name(n).as_ref());
                names.functions.push(Rc::clone(&n));
                names.mixins.push(n);
            }
        }
    }
    names
}

impl ForwardView {
    pub(super) fn new(
        module: Rc<Module>,
        prefix: Option<&str>,
        show: Option<&[ForwardMember]>,
        hide: Option<&[ForwardMember]>,
    ) -> Self {
        let filters = if prefix.is_none() && show.is_none() && hide.is_none() {
            None
        } else {
            Some(Box::new(ForwardFilterView {
                prefix: prefix.map(|p| normalize_var_name(p).into_owned()),
                show: show.map(clause_names),
                hide: hide.map(clause_names).unwrap_or_default(),
                shadowed: MemberNames::default(),
            }))
        };
        ForwardView { module, filters }
    }

    fn keys(&self, kind: MemberKind) -> Rc<MemberKeys> {
        let mut keys = self.module.member_keys(kind);
        let Some(f) = &self.filters else {
            return keys;
        };
        if let Some(prefix) = &f.prefix {
            keys = MemberKeys::flat(keys.names().map(|n| Rc::from(format!("{prefix}{n}"))).collect());
        }
        if let Some(show) = &f.show {
            // The CLAUSE's order, not the module's: dart intersects the
            // `show` set with the map's keys.
            let present: FxHashSet<&str> = keys.names().collect();
            let mut seen: FxHashSet<&str> = FxHashSet::default();
            let mut shown: Vec<Rc<str>> = Vec::new();
            for n in show.of(kind) {
                let s = n.as_ref();
                if present.contains(s) && seen.insert(s) {
                    shown.push(Rc::clone(n));
                }
            }
            keys = MemberKeys::flat(shown);
        } else {
            keys = keys.without(f.hide.of(kind));
        }
        keys.without(f.shadowed.of(kind))
    }

    fn extend_shadowed(&mut self, kind: MemberKind, lost: Vec<Rc<str>>) {
        let f = self
            .filters
            .get_or_insert_with(|| Box::new(ForwardFilterView::default()));
        f.shadowed.of_mut(kind).extend(lost);
    }
}

/// Top-level `@import` of a file that brought in `@forward`s, recorded lazily
/// so view shadowing is only resolved if `meta.module-*` actually asks.
pub(super) struct ImportedForwards {
    /// How many own declarations of each kind existed before this `@import`.
    own_lens: PerKind<usize>,
    /// Direct `@forward`s of the imported file.
    views: Vec<ForwardView>,
    /// Any nested `@import`s of forwarding files inside the imported file.
    nested: Vec<ImportedForwards>,
}

/// The keys of one of dart's member maps.
pub(super) struct MemberKeys {
    /// Each name with the index in `parts` of the map it is read from.
    entries: Vec<(Rc<str>, usize)>,
    /// For a `MergedMapView`, the key lists of the maps it merged. Empty for
    /// any other map.
    parts: Vec<Vec<Rc<str>>>,
}

impl MemberKeys {
    fn flat(names: Vec<Rc<str>>) -> Rc<Self> {
        Rc::new(MemberKeys {
            entries: names.into_iter().map(|n| (n, 0)).collect(),
            parts: Vec::new(),
        })
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(n, _)| n.as_ref())
    }

    /// Drop `hidden` names. An empty list leaves the map as it is, merged or
    /// not; a filtered one is no longer a `MergedMapView`.
    fn without(self: Rc<Self>, hidden: &[Rc<str>]) -> Rc<Self> {
        if hidden.is_empty() {
            return self;
        }
        let hidden: FxHashSet<&str> = hidden.iter().map(Rc::as_ref).collect();
        let kept = self
            .entries
            .iter()
            .filter(|(n, _)| !hidden.contains(n.as_ref()))
            .map(|(n, _)| Rc::clone(n))
            .collect();
        MemberKeys::flat(kept)
    }

    /// dart's `MergedMapView`. A repeated key keeps its first position and
    /// reads from the last map that has it. A map that is itself merged is
    /// taken apart, and its parts are added in the order its keys first read
    /// from them: a module that shadows a forwarded member and is then
    /// forwarded itself lists differently from the way it lists on its own.
    fn merge(maps: &[Rc<MemberKeys>]) -> Rc<Self> {
        let mut entries: Vec<(Rc<str>, usize)> = Vec::new();
        let mut parts: Vec<Vec<Rc<str>>> = Vec::new();
        let mut index: HashMap<Rc<str>, usize> = HashMap::default();
        let mut add = |part: Vec<Rc<str>>| {
            let part_idx = parts.len();
            for name in &part {
                if let Some(&at) = index.get(name.as_ref()) {
                    entries[at].1 = part_idx;
                } else {
                    index.insert(Rc::clone(name), entries.len());
                    entries.push((Rc::clone(name), part_idx));
                }
            }
            parts.push(part);
        };
        for map in maps {
            if map.parts.is_empty() {
                add(map.entries.iter().map(|(n, _)| Rc::clone(n)).collect());
                continue;
            }
            let mut added = vec![false; map.parts.len()];
            for &(_, part) in &map.entries {
                if !std::mem::replace(&mut added[part], true) {
                    add(map.parts[part].clone());
                }
            }
        }
        Rc::new(MemberKeys { entries, parts })
    }
}

/// Resolved result of replaying [`ImportedForwards`] events once on demand.
struct ResolvedImports {
    own_alive: PerKind<Vec<bool>>,
    forwards: Vec<ForwardView>,
}

/// Dynamic order data boxed inside [`OwnOrder::Recorded`].
struct RecordedOrder {
    names: PerKind<DeclaredNames>,
    imports: Vec<ImportedForwards>,
    resolved: std::cell::OnceCell<ResolvedImports>,
}

/// How a module's own declarations are represented until `meta.module-*` asks.
enum OwnOrder {
    /// No own public declarations (plain CSS or forwarding/rules-only module).
    Empty,
    /// Order is statically determined by scanning top-level AST statements
    /// (used under [`crate::arena::ScopedAlloc`], where freeing the AST is a
    /// no-op).
    Static(Box<[Stmt]>),
    /// Compact static name buffers extracted once so the AST can be freed
    /// immediately (used under the default system allocator). May contain
    /// duplicate declarations, deduplicated lazily if listed.
    CompactStatic(Box<PerKind<DeclaredNames>>),
    /// Dynamically recorded during evaluation.
    Recorded(Box<RecordedOrder>),
}

/// Cached `listed_members` result for one kind, keyed by live table length.
type ListedCache = RefCell<Option<(usize, Rc<[Rc<str>]>)>>;

/// A module's recorded order and the listings computed from it. Neither changes
/// once the module has loaded, so each listing is computed at most once; that
/// also keeps a deep diamond of `@forward`s linear.
pub(super) struct ModuleOrder {
    own: OwnOrder,
    forwards: Vec<ForwardView>,
    keys: [std::cell::OnceCell<Rc<MemberKeys>>; 3],
    /// Cached `listed_members` result per kind, keyed by the live member
    /// table's length (module tables only ever grow, so the same length means
    /// the exact same key set).
    listed: [ListedCache; 3],
}

impl ModuleOrder {
    pub(super) fn empty(forwards: Vec<ForwardView>) -> Self {
        ModuleOrder {
            own: OwnOrder::Empty,
            forwards,
            keys: Default::default(),
            listed: Default::default(),
        }
    }

    pub(super) fn static_sheet(stmts: Box<[Stmt]>, forwards: Vec<ForwardView>) -> Self {
        ModuleOrder {
            own: OwnOrder::Static(stmts),
            forwards,
            keys: Default::default(),
            listed: Default::default(),
        }
    }

    pub(super) fn compact_static(stmts: &[Stmt], forwards: Vec<ForwardView>) -> Self {
        let (mut v_bytes, mut v_cnt) = (0usize, 0usize);
        let (mut f_bytes, mut f_cnt) = (0usize, 0usize);
        let (mut m_bytes, mut m_cnt) = (0usize, 0usize);
        for stmt in stmts {
            match stmt {
                Stmt::VarDecl(v) if v.namespace.is_none() && !is_private_member(&v.name) => {
                    v_bytes += v.name.len();
                    v_cnt += 1;
                }
                Stmt::FunctionDef(c) if !is_private_member(&c.name) => {
                    f_bytes += c.name.len();
                    f_cnt += 1;
                }
                Stmt::MixinDef(c) if !is_private_member(&c.name) => {
                    m_bytes += c.name.len();
                    m_cnt += 1;
                }
                _ => {}
            }
        }
        let mut names = PerKind {
            vars: DeclaredNames::with_capacity(v_bytes, v_cnt),
            functions: DeclaredNames::with_capacity(f_bytes, f_cnt),
            mixins: DeclaredNames::with_capacity(m_bytes, m_cnt),
        };
        for stmt in stmts {
            match stmt {
                Stmt::VarDecl(v) if v.namespace.is_none() && !is_private_member(&v.name) => {
                    names.vars.push(&v.name);
                }
                Stmt::FunctionDef(c) if !is_private_member(&c.name) => {
                    names.functions.push(&c.name);
                }
                Stmt::MixinDef(c) if !is_private_member(&c.name) => {
                    names.mixins.push(&c.name);
                }
                _ => {}
            }
        }
        ModuleOrder {
            own: OwnOrder::CompactStatic(Box::new(names)),
            forwards,
            keys: Default::default(),
            listed: Default::default(),
        }
    }

    pub(super) fn recorded(
        names: PerKind<DeclaredNames>,
        forwards: Vec<ForwardView>,
        imports: Vec<ImportedForwards>,
    ) -> Self {
        ModuleOrder {
            own: OwnOrder::Recorded(Box::new(RecordedOrder {
                names,
                imports,
                resolved: std::cell::OnceCell::new(),
            })),
            forwards,
            keys: Default::default(),
            listed: Default::default(),
        }
    }
}

/// Extract a static module's own public member names of `kind` in source order,
/// deduplicating redeclarations on first occurrence.
fn static_own_names(stmts: &[Stmt], kind: MemberKind) -> Vec<Rc<str>> {
    let mut out: Vec<Rc<str>> = Vec::new();
    let mut seen: FxHashSet<Rc<str>> = FxHashSet::default();
    let mut push_unique = |raw: &str, is_var: bool| {
        let norm = if is_var {
            normalize_var_name(raw)
        } else {
            normalize_arg_name(raw)
        };
        if !is_private_member(&norm) && !seen.contains(norm.as_ref()) {
            let rc: Rc<str> = Rc::from(norm.as_ref());
            seen.insert(Rc::clone(&rc));
            out.push(rc);
        }
    };
    match kind {
        MemberKind::Variable => {
            for stmt in stmts {
                if let Stmt::VarDecl(v) = stmt {
                    if v.namespace.is_none() {
                        push_unique(&v.name, true);
                    }
                }
            }
        }
        MemberKind::Function => {
            for stmt in stmts {
                if let Stmt::FunctionDef(c) = stmt {
                    push_unique(&c.name, false);
                }
            }
        }
        MemberKind::Mixin => {
            for stmt in stmts {
                if let Stmt::MixinDef(c) = stmt {
                    push_unique(&c.name, false);
                }
            }
        }
    }
    out
}

/// Deduplicate and normalize a compact static [`DeclaredNames`] buffer.
fn compact_own_names(raw: &DeclaredNames, kind: MemberKind) -> Vec<Rc<str>> {
    let is_var = matches!(kind, MemberKind::Variable);
    let mut out: Vec<Rc<str>> = Vec::with_capacity(raw.len());
    let mut seen: FxHashSet<Rc<str>> = FxHashSet::default();
    for name in raw.iter() {
        let norm = if is_var {
            normalize_var_name(name)
        } else {
            normalize_arg_name(name)
        };
        if !is_private_member(&norm) && !seen.contains(norm.as_ref()) {
            let rc: Rc<str> = Rc::from(norm.as_ref());
            seen.insert(Rc::clone(&rc));
            out.push(rc);
        }
    }
    out
}

/// Which active view(s) currently expose a given key during [`replay_imports`].
/// Usually one view; `Many` handles two direct `@forward`s of the same module.
enum ViewOwner {
    One(usize),
    Many(Vec<usize>),
}

impl ViewOwner {
    fn add(&mut self, id: usize) {
        match self {
            ViewOwner::One(prev) if *prev == id => {}
            ViewOwner::One(prev) => {
                let p = *prev;
                *self = ViewOwner::Many(vec![p, id]);
            }
            ViewOwner::Many(ids) => {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
}

/// Replay a sequence of top-level `@import` forward events against `initial`
/// views and `own_names`, marking removed indices in `own_alive`.
///
/// Tracks the live owner of every key in a `HashMap` so each view's keys are
/// fetched once (O(M·K)) instead of re-scanning every prior view on every
/// import (O(M²·K)).
fn replay_imports(
    initial: Vec<ForwardView>,
    events: &[ImportedForwards],
    own_alive: &mut PerKind<Vec<bool>>,
    own_index: &PerKind<HashMap<Rc<str>, Vec<usize>>>,
) -> Vec<ForwardView> {
    struct ActiveView {
        view: ForwardView,
        shadowed: PerKind<Vec<Rc<str>>>,
    }

    let mut views: Vec<ActiveView> = Vec::with_capacity(initial.len());
    let mut order: Vec<usize> = Vec::with_capacity(initial.len());
    let mut owners: PerKind<HashMap<Rc<str>, ViewOwner>> = PerKind::default();

    for view in initial {
        let id = views.len();
        for kind in KINDS {
            let keys = view.keys(kind);
            if keys.entries.is_empty() {
                continue;
            }
            let map = owners.of_mut(kind);
            for (name, _) in &keys.entries {
                if let Some(existing) = map.get_mut(name.as_ref()) {
                    existing.add(id);
                } else {
                    map.insert(Rc::clone(name), ViewOwner::One(id));
                }
            }
        }
        views.push(ActiveView {
            view,
            shadowed: PerKind::default(),
        });
        order.push(id);
    }

    for ev in events {
        let imported_views = if ev.nested.is_empty() {
            ev.views.clone()
        } else {
            replay_imports(ev.views.clone(), &ev.nested, own_alive, own_index)
        };
        if imported_views.is_empty() {
            continue;
        }
        let base_id = views.len();
        let mut loses = vec![false; base_id];
        let mut new_ids: Vec<usize> = Vec::with_capacity(imported_views.len());

        // Group each kind's newly imported keys along with which new view(s)
        // expose them, so prior owners lose each key at most once per import.
        let mut batch: PerKind<HashMap<Rc<str>, ViewOwner>> = PerKind::default();
        for view in imported_views {
            let id = views.len();
            for kind in KINDS {
                let keys = view.keys(kind);
                if keys.entries.is_empty() {
                    continue;
                }
                let map = batch.of_mut(kind);
                for (name, _) in &keys.entries {
                    if let Some(existing) = map.get_mut(name.as_ref()) {
                        existing.add(id);
                    } else {
                        map.insert(Rc::clone(name), ViewOwner::One(id));
                    }
                }
            }
            views.push(ActiveView {
                view,
                shadowed: PerKind::default(),
            });
            new_ids.push(id);
        }

        for kind in KINDS {
            let incoming = std::mem::take(batch.of_mut(kind));
            if incoming.is_empty() {
                continue;
            }
            let alive = own_alive.of_mut(kind);
            let limit = (*ev.own_lens.of(kind)).min(alive.len());
            let own_idx = own_index.of(kind);
            let owner_map = owners.of_mut(kind);

            for (name, new_owner) in incoming {
                if limit > 0 {
                    if let Some(positions) = own_idx.get(name.as_ref()) {
                        for &pos in positions {
                            if pos < limit {
                                alive[pos] = false;
                            }
                        }
                    }
                }
                if let Some(prev) = owner_map.insert(Rc::clone(&name), new_owner) {
                    match prev {
                        ViewOwner::One(prev_id) => {
                            loses[prev_id] = true;
                            views[prev_id].shadowed.of_mut(kind).push(name);
                        }
                        ViewOwner::Many(prev_ids) => {
                            for prev_id in prev_ids {
                                loses[prev_id] = true;
                                views[prev_id].shadowed.of_mut(kind).push(Rc::clone(&name));
                            }
                        }
                    }
                }
            }
        }

        // A forward that loses a name moves behind the ones that do not.
        let mut kept = Vec::with_capacity(order.len() + new_ids.len());
        let mut moved = Vec::new();
        for id in order {
            if loses[id] {
                moved.push(id);
            } else {
                kept.push(id);
            }
        }
        kept.extend(moved);
        kept.extend(new_ids);
        order = kept;
    }

    let mut out = Vec::with_capacity(order.len());
    let mut slots: Vec<Option<ActiveView>> = views.into_iter().map(Some).collect();
    for id in order {
        let mut av = slots[id].take().expect("unique view id");
        for kind in KINDS {
            let lost = std::mem::take(av.shadowed.of_mut(kind));
            if !lost.is_empty() {
                av.view.extend_shadowed(kind, lost);
            }
        }
        out.push(av.view);
    }
    out
}

fn build_own_index(names: &PerKind<DeclaredNames>) -> PerKind<HashMap<Rc<str>, Vec<usize>>> {
    let build = |d: &DeclaredNames| {
        let mut map: HashMap<Rc<str>, Vec<usize>> = HashMap::default();
        for (i, name) in d.iter().enumerate() {
            let norm = normalize_var_name(name);
            if let Some(v) = map.get_mut(norm.as_ref()) {
                v.push(i);
            } else {
                map.insert(Rc::from(norm.as_ref()), vec![i]);
            }
        }
        map
    };
    PerKind {
        vars: build(&names.vars),
        functions: build(&names.functions),
        mixins: build(&names.mixins),
    }
}

impl Module {
    /// The public members of one kind, in dart's order: forwarded ones first,
    /// then the module's own.
    pub(super) fn member_keys(&self, kind: MemberKind) -> Rc<MemberKeys> {
        let order = &self.order;
        let keys = order.keys[kind as usize].get_or_init(|| {
            let (own_names, forwards): (Vec<Rc<str>>, &[ForwardView]) = match &order.own {
                OwnOrder::Empty => (Vec::new(), &order.forwards),
                OwnOrder::Static(stmts) => (static_own_names(stmts, kind), &order.forwards),
                OwnOrder::CompactStatic(raw) => (compact_own_names(raw.of(kind), kind), &order.forwards),
                OwnOrder::Recorded(rec) => {
                    if rec.imports.is_empty() {
                        let own = rec
                            .names
                            .of(kind)
                            .iter()
                            .filter(|n| !is_private_member(n))
                            .map(|n| Rc::from(normalize_var_name(n).as_ref()))
                            .collect();
                        (own, &order.forwards)
                    } else {
                        let resolved = rec.resolved.get_or_init(|| {
                            let mut own_alive = PerKind {
                                vars: vec![true; rec.names.vars.len()],
                                functions: vec![true; rec.names.functions.len()],
                                mixins: vec![true; rec.names.mixins.len()],
                            };
                            let own_index = build_own_index(&rec.names);
                            let forwards = replay_imports(
                                order.forwards.clone(),
                                &rec.imports,
                                &mut own_alive,
                                &own_index,
                            );
                            ResolvedImports { own_alive, forwards }
                        });
                        let alive = resolved.own_alive.of(kind);
                        let own = rec
                            .names
                            .of(kind)
                            .iter()
                            .enumerate()
                            .filter(|(i, n)| alive[*i] && !is_private_member(n))
                            .map(|(_, n)| Rc::from(normalize_var_name(n).as_ref()))
                            .collect();
                        (own, &resolved.forwards)
                    }
                }
            };
            let own = MemberKeys::flat(own_names);
            if forwards.is_empty() {
                return own;
            }
            let mut maps: Vec<_> = forwards.iter().map(|f| f.keys(kind)).collect();
            maps.retain(|m| !m.entries.is_empty());
            if maps.is_empty() {
                return own;
            }
            maps.push(own);
            MemberKeys::merge(&maps)
        });
        Rc::clone(keys)
    }

    /// The names `meta.module-*` lists: [`Self::member_keys`], checked against
    /// the member table, which is the authority on what exists.
    pub(super) fn listed_members(&self, kind: MemberKind) -> Rc<[Rc<str>]> {
        let table_len = match kind {
            MemberKind::Variable => self.vars.borrow().len(),
            MemberKind::Function => self.functions.borrow().len(),
            MemberKind::Mixin => self.mixins.borrow().len(),
        };
        let slot = &self.order.listed[kind as usize];
        if let Some((cached_len, cached)) = slot.borrow().as_ref() {
            if *cached_len == table_len {
                return Rc::clone(cached);
            }
        }
        let keys = self.member_keys(kind);
        let listed: Rc<[Rc<str>]> = match kind {
            MemberKind::Variable => self.filter_listed(&self.vars.borrow(), &self.vars_canon, &keys),
            MemberKind::Function => self.filter_listed(&self.functions.borrow(), &self.fns_canon, &keys),
            MemberKind::Mixin => self.filter_listed(&self.mixins.borrow(), &self.mixins_canon, &keys),
        };
        *slot.borrow_mut() = Some((table_len, Rc::clone(&listed)));
        listed
    }

    fn filter_listed<T>(
        &self,
        table: &HashMap<String, T>,
        canon_cache: &std::cell::Cell<(usize, bool)>,
        keys: &MemberKeys,
    ) -> Rc<[Rc<str>]> {
        if table.is_empty() {
            return Rc::from([]);
        }
        // Fast path: every key in `table` is already canonical (no `_`).
        if keys_canonical(canon_cache, table) {
            let mut names: Vec<Rc<str>> = Vec::with_capacity(keys.entries.len());
            for (name, _) in &keys.entries {
                if table.contains_key(name.as_ref()) {
                    names.push(Rc::clone(name));
                }
            }
            // If every public key in `table` is accounted for (the common case),
            // skip allocating an `FxHashSet`.
            if names.len() == table.len()
                || names.len() == table.keys().filter(|k| !is_private_member(k)).count()
            {
                return Rc::from(names);
            }
            // Rare fallback: a variable appeared after the module loaded (e.g.
            // a mixin `@import`ed a file that wrote a new `!global`).
            let listed_set: FxHashSet<&str> = names.iter().map(Rc::as_ref).collect();
            let mut late: Vec<Rc<str>> = table
                .keys()
                .filter(|k| !is_private_member(k) && !listed_set.contains(k.as_str()))
                .map(|k| Rc::from(k.as_str()))
                .collect();
            late.sort();
            names.extend(late);
            return Rc::from(names);
        }
        let mut left: FxHashSet<String> = table
            .keys()
            .filter(|n| !is_private_member(n))
            .map(|n| normalize_var_name(n).into_owned())
            .collect();
        let mut names: Vec<Rc<str>> = keys
            .entries
            .iter()
            .filter(|(n, _)| left.remove(n.as_ref()))
            .map(|(n, _)| Rc::clone(n))
            .collect();
        // A variable can still appear after the module has loaded: one of its
        // mixins may `@import` a file that writes a new `!global`. Those have
        // no recorded place, so they go last, in an order that is at least
        // the same on every run.
        if !left.is_empty() {
            let mut late: Vec<Rc<str>> = left.into_iter().map(Rc::from).collect();
            late.sort();
            names.extend(late);
        }
        Rc::from(names)
    }
}

impl<'a> Evaluator<'a> {
    /// Create the null slots of a stylesheet's nested `!global` declarations,
    /// and return their borrowed names for [`Self::settle_global_slots`].
    pub(super) fn create_global_slots<'s>(&mut self, stmts: &'s [Stmt]) -> Vec<&'s str> {
        let mut slots: Vec<&'s str> = Vec::new();
        collect_global_var_decls(stmts, &mut slots);
        if slots.is_empty() {
            return slots;
        }
        if let Some(global) = self.scopes.first() {
            let mut vars = global.borrow_mut();
            let mut recorder = self
                .member_order
                .as_deref_mut()
                .filter(|r| Rc::ptr_eq(&r.scope, global));
            if let Some(recorder) = &mut recorder {
                // `unset` lives only for this module's evaluation; size its
                // bucket table on System so it is freed on drop instead of
                // leaving rehashed tables in the bump arena.
                let _paused = crate::arena::pause();
                recorder.unset.reserve(slots.len());
            }
            for &name in &slots {
                if let std::collections::hash_map::Entry::Vacant(e) = vars.entry(name.to_owned()) {
                    e.insert(Value::Null);
                    if let Some(recorder) = &mut recorder {
                        if !is_private_member(name) {
                            recorder.unset.insert(name.to_owned());
                        }
                    }
                }
            }
            if recorder.is_none() {
                slots.clear();
            }
        }
        slots
    }

    /// The stylesheet that created `slots` has ended: those still unassigned
    /// are declared here, as null.
    pub(super) fn settle_global_slots(&mut self, slots: Vec<&str>) {
        if slots.is_empty() {
            return;
        }
        let Some(recorder) = self.member_order.as_deref_mut() else {
            return;
        };
        if recorder.unset.is_empty() {
            return;
        }
        for name in slots {
            if recorder.unset.remove(name) {
                recorder.names.vars.push(name);
                if recorder.unset.is_empty() {
                    break;
                }
            }
        }
    }

    /// A `!global` variable was assigned in the outermost scope; `new` when it
    /// had no entry there.
    #[inline]
    pub(super) fn record_global_variable(&mut self, name: &str, new: bool) {
        let Some(recorder) = self.member_order.as_deref_mut() else {
            return;
        };
        if (!new && recorder.unset.is_empty()) || is_private_member(name) {
            return;
        }
        if !self
            .scopes
            .first()
            .is_some_and(|s| Rc::ptr_eq(s, &recorder.scope))
        {
            return;
        }
        recorder.record_var(name, new);
    }

    /// A top-level `@import` brought in a file with these `@forward`s: record
    /// them lazily on `self.forwarded.imports` so view shadowing is only
    /// computed if `meta.module-*` actually asks.
    pub(super) fn record_imported_forwards(
        &mut self,
        views: Vec<ForwardView>,
        nested: Vec<ImportedForwards>,
    ) {
        if views.is_empty() && nested.is_empty() {
            return;
        }
        let Some(recorder) = self.member_order.as_deref() else {
            return;
        };
        self.forwarded.imports.push(ImportedForwards {
            own_lens: recorder.own_lens(),
            views,
            nested,
        });
    }
}
