//! Declarative item recipes and bench associations from the installed scripts.
use crate::vehicle_content::{attribute, parse_nodes, strip_comments, Node};
use std::{collections::HashMap, fs, path::Path};

pub fn tool_wear_multiplier(flag: &str) -> Option<u8> {
    match flag {
        "MayDegradeHeavy" => Some(1),
        "MayDegrade" => Some(2),
        "MayDegradeLight" => Some(3),
        "MayDegradeVeryLight" => Some(6),
        _ => None,
    }
}

/// Exact reason a script recipe was not accepted by this catalog's parser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// A row or value could not be parsed (`what` names the construct).
    Malformed { what: &'static str, text: String },
    /// Required block or metadata attribute is absent or invalid.
    Missing(&'static str),
    UnsupportedAttribute(String),
    UnsupportedBlock { kind: String, name: String },
    UnsupportedLine(String),
    /// Input option that is not `mode:*`, `mappers[..]` or `flags[..]`.
    UnsupportedInputOption(String),
    /// Input flag with no implemented semantics (e.g. `ResearchInput`).
    UnsupportedInputFlag(String),
    /// `OnTest` / `OnCreate` callback without an implementation.
    UnsupportedCallback { attribute: &'static str, value: String },
    /// Semantic guard on an otherwise supported feature.
    Constraint(&'static str),
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed { what, text } => write!(f, "malformed {what}: {text}"),
            Self::Missing(what) => write!(f, "missing or invalid {what}"),
            Self::UnsupportedAttribute(key) => write!(f, "unsupported attribute: {key}"),
            Self::UnsupportedBlock { kind, name } => write!(f, "unsupported block: {kind} {name}"),
            Self::UnsupportedLine(line) => write!(f, "unsupported line: {line}"),
            Self::UnsupportedInputOption(option) => write!(f, "unsupported input option: {option}"),
            Self::UnsupportedInputFlag(flag) => write!(f, "unsupported input flag: {flag}"),
            Self::UnsupportedCallback { attribute, value } => {
                write!(f, "unsupported callback: {attribute} {value}")
            }
            Self::Constraint(rule) => write!(f, "constraint failed: {rule}"),
        }
    }
}

/// A rejected `craftRecipe`, reported only when diagnostics are requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipeDiagnostic {
    pub id: String,
    pub reason: Rejection,
}

fn malformed(what: &'static str, node: &Node) -> Rejection {
    let text = match node {
        Node::Line(line) => line.clone(),
        Node::Attribute(key, value) => format!("{key} = {value}"),
        Node::Block(kind, name, _) => format!("{kind} {name}"),
    };
    Rejection::Malformed { what, text }
}

#[derive(Debug, Default)]
pub struct Catalog {
    diagnostics: Option<Vec<RecipeDiagnostic>>,
    pub recipes: HashMap<String, Recipe>,
    pub evolved: HashMap<String, EvolvedRecipe>,
    pub research: HashMap<String, ResearchRecipe>,
    /// ScriptManager.checkAutoLearn also considers non-researchable recipes.
    pub automatic: HashMap<String, ResearchRecipe>,
    pub benches: HashMap<String, Vec<String>>,
    pub drying_recipes: HashMap<String, DryingRecipe>,
    pub drying_anchors: HashMap<String, String>,
    pub drying_logic: HashMap<String, DryingLogic>,
    mapped_research: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct EvolvedRecipe {
    pub template: String,
    pub base: String,
    pub result: String,
    pub max_ingredients: usize,
    pub cookable: bool,
    pub allow_cooked_base: bool,
    pub allow_frozen: bool,
    pub allow_spice_first: bool,
    pub minimum_water: f32,
}

/// A processor recipe with one variable item-count input and a paired output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryingRecipe {
    pub seconds: i64,
    pub tag: String,
    pub input: String,
    pub output: String,
    pub minimum: usize,
    pub maximum: usize,
    pub overlays: Vec<String>,
    pub script_version: i64,
    /// Accepted (input, output) item pairs. Grain recipes have one pair; leather recipes carry
    /// the authored itemMapper, whose key is the output and whose value is the input.
    pub pairs: Vec<(String, String)>,
    /// Authored overlayMapper entries (input item, style) and its default style.
    pub overlay_inputs: Vec<(String, String)>,
    pub overlay_default: Option<String>,
}

impl DryingRecipe {
    pub fn output_for(&self, input: &str) -> Option<&str> {
        self.pairs.iter().find(|(from, _)| from == input).map(|(_, to)| to.as_str())
    }

    /// The overlay style the stock input-specific mapper selects for `input`.
    pub fn overlay_for(&self, input: &str) -> Option<&str> {
        self.overlay_inputs
            .iter()
            .find(|(from, _)| from == input)
            .map(|(_, style)| style)
            .or(self.overlay_default.as_ref())
            .map(String::as_str)
            .or_else(|| self.overlays.first().map(String::as_str))
    }
}

/// Per-processor values authored on the entity (resource capacity and action animation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryingLogic {
    pub capacity: usize,
    pub anim: String,
}

#[derive(Clone, Debug)]
pub struct ResearchRecipe {
    pub time: i64,
    pub tags: Vec<String>,
    pub skills: Vec<(String, u8)>,
    pub need_to_learn: bool,
    pub meta_recipe: Option<String>,
    pub auto_learn_any: Vec<(String, u8)>,
    pub auto_learn_all: Vec<(String, u8)>,
    pub research_skill: Option<u8>,
    pub research_any: Vec<String>,
    pub research_all: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Recipe {
    pub time: i64,
    pub tags: Vec<String>,
    pub skills: Vec<(String, u8)>,
    pub need_to_learn: bool,
    pub meta_recipe: Option<String>,
    pub auto_learn_any: Vec<(String, u8)>,
    pub auto_learn_all: Vec<(String, u8)>,
    pub xp: Vec<(String, f32)>,
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
    pub mappers: HashMap<String, OutputMapper>,
    pub smithing: bool,
    pub make_milk_from_powder: bool,
    pub open_and_eat: bool,
    pub make_coffee: bool,
    pub minor_condition: bool,
    /// Redistributes the consumed weapon's parts after creating the mapped variant.
    pub transfer_weapon_parts: bool,
    pub make_sushi: bool,
    pub fixing_factor: Option<u8>,
    /// `RecipeCodeOnCreate.sharpenBlade` (whetstone or file) or `sharpenBladeGrindstone`.
    pub sharpen_blade: bool,
    /// `sharpenBladeGrindstone`: the bench is the tool, so there is no tool row or tool wear.
    pub sharpen_grindstone: bool,
    /// `RecipeCodeOnCreate.ripClothing` with `RemoveResultItems`: the authored output rows are
    /// placeholders that stock discards; the callback creates the scraps from the consumed garment.
    pub rip_clothing: bool,
    /// `RecipeCodeOnCreate.pickAramidThread`: the first created item's uses come from the consumed
    /// garment's coverage, and a `base:buckle` garment also returns a fresh buckle.
    pub pick_aramid_thread: bool,
    /// `RecipeCodeOnCreate.fixFishingRope`: the last consumed fishing line / hook tagged items, in
    /// recipe row order, are written to the first created item's `fishing_*Type` modData.
    pub fix_fishing_rope: bool,
    /// `RecipeCodeOnCreate.dismantleFishingNet`: the first created item gets 1..=5 uses.
    pub dismantle_fishing_net: bool,
    /// `RecipeCodeOnCreate.knappFlake`: Flint Knapping skill can grant a second flake.
    pub knapp_flake: bool,
    /// An outputless card draw or dice roll published as stock player speech.
    pub table_game: Option<TableGame>,
    /// Marks a replacement lottery ticket and refuses a second scratch.
    pub scratch_ticket: bool,
    /// Applies a consumed dye sample to the kept unworn garment.
    pub dye_clothes: bool,
    /// `RecipeCodeOnCreate.carveSpear`: the first created item's condition is
    /// `clamp(2 + Carving + (0 or 1), 2, max)`, written after InheritCondition.
    pub carve_spear: bool,
    /// `RecipeCodeOnCreate.slightlyMoreDurable`: the first created item gains one unclamped
    /// condition point when a consumed item carries `base:inferiorbinding`.
    pub slightly_more_durable: bool,
    /// `RecipeCodeOnCreate.dismantleSpear`: a created `Base.LongStick` takes the consumed spear's
    /// condition (`setConditionFrom`), `Base.LongStickBroken` is skipped and any other created
    /// item takes the spear's head condition (`setConditionFromHeadCondition`).
    pub dismantle_spear: bool,
    /// `RecipeCodeOnCreate.fireHardenSpear`: the first created item copies the first consumed spear's
    /// condition state, then takes `clamp(copied + Carving + (0 or 1), 2, max)`.
    pub fire_harden_spear: bool,
    /// `RecipeCodeOnCreate.untieHeadband`: the first created strips become dirty when the first
    /// consumed clothing has dirtyness > 15 or blood level > 25.
    pub untie_headband: bool,
    /// `RecipeCodeOnCreate.sewHideJacket`: both visual texture fields roll 0/1 from Tailoring.
    pub sew_hide_jacket: bool,
    /// `RecipeCodeOnCreate.setEcruColor`: the first created item is dyed ecru.
    pub set_ecru_color: bool,
    /// `RecipeCodeOnTest.openFire`: a lit fire must be in the actor's same-floor 3x3, checked at
    /// start and completion.
    pub open_fire: bool,
    /// `RecipeCodeOnCreate.smeltIronOrSteel{Small,Medium,MediumPlus,Large,Ingot}`: uses added to the
    /// first consumed drainable (zero when none) and written, clamped, onto the first created drainable.
    pub smelt_uses: Option<i32>,
    /// `RecipeCodeOnCreate.replaceSawBlade`: the callback also returns a fresh blade of consumed
    /// item 1's type carrying consumed item 0's (the old saw's) condition.
    pub replace_saw_blade: bool,
    /// `RecipeCodeOnCreate.scrapJewellery`: each consumed item returns one fresh gem per matching
    /// `base:<gem>jewellery` tag and two per `base:2<gem>jewellery` tag.
    pub scrap_jewellery: bool,
    /// Stock food-naming `OnCreate` callbacks: slice / muffin / bowl names for created food.
    pub food_name: Option<FoodName>,
    /// `RecipeCodeOnCreate.cutChicken` / `cutSmallAnimal`: created food is rescaled from the
    /// single consumed food after ordinary inheritance.
    pub food_cut: Option<FoodCut>,
    pub food_prep: Option<FoodPrep>,
    /// Preserving callbacks: `makeJar`, `applyLidCondition`, `placeItemTypeInBox`, `unpackItemTypeFromBox`.
    pub jarring: Option<Jarring>,
    pub cut_fillet: bool,
    /// `RecipeCodeOnTest.cutFish` + `RecipeCodeOnCreate.cutFish` (`SliceFillet`): each Food item must
    /// weigh more than 0.6; the callback splits the first consumed fish into the created fillets
    /// and adds guts and roe from raw fish.
    pub cut_fish: bool,
    /// `RecipeCodeOnCreate.sliceAnimalHead`: a non-rotten consumed head also returns `Base.Animal_Brain`.
    pub slice_head: bool,
    pub purify_water: bool,
    pub log_stack: Option<LogStack>,
    pub open_water_can: bool,
    pub open_can_with_knife: bool,
    pub unlabeled_can: Option<UnlabeledCan>,
    pub copy_key: bool,
    pub battery_salvage: Option<BatterySalvage>,
    /// `RecipeCodeOnCreate.torchBatteryInsert`.
    pub battery_insert: bool,
    /// `RecipeCodeOnCreate.dismantleElectronics`.
    pub dismantle_electronics: bool,
    /// `RecipeCodeOnCreate.radioCraft`.
    pub radio_craft: bool,
    /// `refillHurricaneLantern` / `refillBlowTorch`.
    pub refill: Option<Refill>,
    /// `refillLighter` / `refillLighterGasoline`: edit the kept lighter in place.
    pub lighter_refill: Option<LighterRefill>,
    /// `addOxygenTank` / `removeOxygenTank`: edit the kept suit or SCBA in place.
    pub oxygen_tank: Option<OxygenTank>,
    /// `addGasFilter` / `removeGasFilter`: edit the kept gas mask, respirator or improvised mask in place.
    pub gas_filter: Option<GasFilter>,
    /// An `Unseal` row opens the retained sealed beverage container in place.
    pub unseal: bool,
    /// `RecipeCodeOnCreate.assignRagFilterLife`: the created mask takes the destroyed rag's life.
    pub rag_filter_life: bool,
    /// `placeInBox` (with `genericPacking`) / `unpackBox`: drainable charges travel in the box's mod data.
    pub packing: Option<Packing>,
    /// `RecipeCodeOnTest.genericPacking`: every consumed item must be pristine. Authored with
    /// `placeInBox` (`Packing::Place`) or with no `OnCreate` at all (stack/carton recipes).
    pub generic_packing: bool,
    /// `RecipeCodeOnTest.breakGlass`: items with a fluid container must have it empty.
    pub break_glass: bool,
    /// `RecipeCodeOnTest.hotFluidContainer`: fluid containers need item heat strictly above 1.6.
    pub hot_fluid_container: bool,
    /// `RecipeCodeOnTest.canAddToPack`: a PACKED drainable at full uses is refused.
    pub can_add_to_pack: bool,
    /// `RecipeCodeOnCreate.addToPack`: the first kept drainable gains one use.
    pub add_to_pack: bool,
}

/// Stock box packing callbacks that carry drainable charges through a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packing {
    /// `RecipeCodeOnTest.genericPacking` + `RecipeCodeOnCreate.placeInBox`: the first created
    /// box stores every consumed drainable's `getCurrentUsesFloat()` as `drainable0`, `drainable1`...
    Place,
    /// `RecipeCodeOnCreate.unpackBox`: the created drainables read those keys back from the consumed box.
    Unpack,
}

/// Stock oxygen tank callbacks, each paired with its `OnTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OxygenTank {
    /// `addOxygenTank` / `noOxygenTank`: the consumed tank's charge moves onto the clothing.
    Add,
    /// `removeOxygenTank` / `haveOxygenTank`: the stored tank is created again.
    Remove,
}

/// Stock gas filter callbacks, each paired with its `OnTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GasFilter {
    /// `addGasFilter` / `noFilter`: the first destroyed filter or rag moves onto the first kept mask.
    Add,
    /// `removeGasFilter` / `haveFilter`: the stored filter is created again.
    Remove,
}

/// Stock lighter refills that rewrite the first kept drainable and create nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LighterRefill {
    /// `RecipeCodeOnCreate.refillLighter`: uses float of the consumed fluid plus 0.3.
    Fluid,
    /// `RecipeCodeOnCreate.refillLighterGasoline`: filled to its maximum uses.
    Gasoline,
}

/// Stock refill `OnCreate` callbacks that move fuel into a freshly created drainable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refill {
    /// `RecipeCodeOnCreate.refillHurricaneLantern`.
    Lantern,
    /// `RecipeCodeOnCreate.refillBlowTorch`.
    BlowTorch,
}

/// Stock `OnCreate` callbacks that return a battery for each consumed device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatterySalvage {
    /// `dismantleFlashlight`.
    Flashlight,
    /// `dismantleMiscElectronics`.
    MiscElectronics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlabeledCan {
    Mystery,
    Dented,
}

/// `RecipeCodeOnCreate.inheritFoodDisplayName`, `name_muffins` and `inheritFoodNameBowl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoodName {
    Slice,
    Muffins,
    Bowl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableGame {
    Card,
    Dice,
}

/// `RecipeCodeOnCreate.cutChicken` (shared hunger ratio over the outputs) and `cutSmallAnimal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoodCut {
    Poultry,
    SmallAnimal,
}

/// `RecipeCodeOnCreate.makeOmelette` (sum of consumed egg nutrition) and `openMacAndCheese`
/// (the created pasta divided by six).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoodPrep {
    Omelette,
    MacAndCheese,
}

/// The jar preserving callbacks of `recipes_jarring.txt` and the jar box rows of `recipes_packing.txt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jarring {
    /// `makeJar`: summed food, lid wear and the sealed jar's saved weight.
    Make,
    /// `applyLidCondition`: a fresh lid carrying the opened jar's `LidCondition`.
    Open,
    /// `placeItemTypeInBox`: the consumed full types are recorded on the box.
    Pack,
    /// `unpackItemTypeFromBox`: the recorded full types replace the default outputs.
    Unpack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogStack {
    Create,
    Split,
}

#[derive(Clone, Debug)]
pub struct Input {
    pub count: usize,
    pub alternatives: Vec<String>,
    pub tags: bool,
    pub mode: Mode,
    pub item_count: bool,
    pub allow_favorite: bool,
    pub allow_broken: bool,
    pub require_damaged: bool,
    /// Stock `IsUndamaged`: `!item.isDamaged()`, so an item without a condition passes.
    pub require_undamaged: bool,
    /// Stock `IsSharpenable`: below maximum sharpness, or (without Sharpness) a positive head/ordinary condition.
    pub require_sharpenable: bool,
    pub require_not_empty: bool,
    /// Stock `NotFull`: drainables, battery radios and weapon parts below full charge.
    pub require_not_full: bool,
    /// Stock `IsFull`: drainables, battery radios, weapon parts and fluid containers at full charge.
    pub require_full: bool,
    pub item_is_fluid: bool,
    pub inherit_uses: bool,
    pub inherit_uses_and_empty: bool,
    pub require_empty: bool,
    pub allow_frozen: bool,
    pub allow_rotten: bool,
    pub require_cooked: bool,
    pub require_uncooked: bool,
    pub inherit_color: bool,
    pub inherit_favorite: bool,
    /// Stock `InheritEquipped`: an equipped source hands its primary/secondary hand to the output.
    pub inherit_equipped: bool,
    pub inherit_condition: bool,
    pub inherit_ammunition: bool,
    pub inherit_sharpness: bool,
    /// Stock `IsHeadPart`: the first such input seeds the output's head condition.
    pub is_head_part: bool,
    /// Stock `InheritHeadCondition`: the first such input's head condition is carried over.
    pub inherit_head_condition: bool,
    pub inherit_model_variation: bool,
    /// Stock CopyClothing: the first such input's clothing state is copied onto every clothing output.
    pub copy_clothing: bool,
    pub require_not_worn: bool,
    pub inherit_name: bool,
    pub inherit_food: bool,
    pub inherit_weight: bool,
    pub inherit_food_age: bool,
    pub inherit_freezing_time: bool,
    pub inherit_cooked: bool,
    pub wear_multiplier: Option<u8>,
    pub sharpness_check: bool,
    pub require_not_dull: bool,
    /// Stock teaches the item's researchable recipes after a successful craft.
    pub research_input: bool,
    /// Stock `DontReplace`: an item with `ReplaceOnUse`/`ReplaceOnDeplete` is destroyed whole.
    pub dont_replace: bool,
    /// Stock `IsExclusive`: every item selected for this row shares one full type.
    pub is_exclusive: bool,
    /// Stock `IsSealed`: the item's fluid container still has `canPlayerEmpty` cleared.
    pub require_sealed: bool,
    /// Stock `Unseal`: the retained item's container is opened in place after the craft.
    pub unseal: bool,
    /// Stock `InputScript.amounts`, parallel to `alternatives`: the `N:` prefix of
    /// an alternative, or the row's base `count` when it has none.
    pub amounts: Vec<usize>,
    pub mappers: Vec<String>,
    pub fluid: Option<FluidInput>,
    pub io_index: usize,
}

/// Rows with more slots than this are not accepted (matching work grows with them).
const MAX_ROW_SLOTS: usize = 2048;

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Input {
    /// Stock `InputScript.getIntAmount()` after parsing: when a row lists more
    /// than one distinct per-alternative amount (`3:Base.DuctTape;1:Base.Rope`)
    /// stock overwrites the row amount with 1 (the authored `item N` is only the
    /// default for unprefixed alternatives), so every amount is relative to 1.
    pub fn row_amount(&self) -> usize {
        let distinct = self.amounts.iter().any(|&amount| Some(&amount) != self.amounts.first());
        if distinct { 1 } else { self.count }
    }

    /// Whether any alternative's relative scale differs from 1.
    pub fn is_scaled(&self) -> bool {
        let row = self.row_amount();
        self.amounts.iter().any(|&amount| amount != row)
    }

    /// Demand slots per unit of the row, so each item's credit
    /// `uses * row / amount` is a whole number of slots.
    pub fn unit_scale(&self) -> usize {
        if !self.is_scaled() {
            return 1;
        }
        let row = self.row_amount();
        self.amounts.iter().fold(1usize, |scale, &amount| {
            let step = amount / gcd(amount, row);
            (scale / gcd(scale, step)).saturating_mul(step)
        })
    }

    pub fn demand_slots(&self) -> usize {
        self.row_amount().saturating_mul(self.unit_scale())
    }

    /// Stock `InputScript.getAmount(item)`; 1 for a type the row does not list.
    pub fn amount_for(&self, full_type: &str) -> f32 {
        self.alternatives
            .iter()
            .position(|name| name.eq_ignore_ascii_case(full_type))
            .map_or(1.0, |index| self.amounts[index] as f32)
    }

    /// Stock `InputScript.getRelativeScale(item)`, computed in `f32`.
    pub fn relative_scale(&self, full_type: &str) -> f32 {
        let amount = self.amount_for(full_type);
        let row = self.row_amount();
        if row == 0 || amount == 0.0 {
            1.0
        } else {
            amount / row as f32
        }
    }

    /// Slots an item with `uses` remaining uses fills. Stock credits
    /// `min(uses / scale, uses)` of the row amount to each selected item.
    pub fn slot_capacity(&self, full_type: &str, uses: i32) -> usize {
        let uses = usize::try_from(uses).unwrap_or(0);
        if !self.is_scaled() {
            return uses.min(self.count);
        }
        let amount = self
            .alternatives
            .iter()
            .position(|name| name.eq_ignore_ascii_case(full_type))
            .map_or(1, |index| self.amounts[index]);
        let unit = self.unit_scale();
        let scaled = uses.saturating_mul(self.row_amount()).saturating_mul(unit) / amount;
        scaled.min(uses.saturating_mul(unit)).min(self.demand_slots())
    }

    /// Rows whose quantities stock can scale per alternative without any other
    /// per-item behaviour (mapping, inheritance, fluids, keeping, counting).
    fn plain_scaled(&self, inherits_food: bool) -> bool {
        // An `IsExclusive` row holds one full type, so the chosen type's authored amount
        // is the whole row; only then may item counting, destroy/keep and mappers combine
        // with per-alternative amounts. Everything else keeps the plain-consumed guard.
        let exclusive_plain = (self.is_exclusive || inherits_food) && self.fluid.is_none();
        // A kept row counts whole items; its drainable/food uses are never charged.
        (self.mode == Mode::Use || exclusive_plain && (self.mode == Mode::Destroy || self.item_count))
            && !self.tags
            && (!self.item_count || exclusive_plain)
            && self.fluid.is_none()
            && !self.item_is_fluid
            && (self.mappers.is_empty() || exclusive_plain)
            && !self.research_input
            && self.wear_multiplier.is_none()
            && !(self.sharpness_check
                || self.require_not_dull
                || self.require_sharpenable
                || self.inherit_uses
                || self.inherit_uses_and_empty
                || self.require_empty
                || self.require_not_empty
                || self.require_not_full
                // IsFull is a pure item test; the exclusive row's single type keeps it valid.
                || (self.require_full && !exclusive_plain)
                || self.require_cooked
                || self.require_uncooked
                || self.inherit_color
                || self.inherit_equipped
                // The row shares one type, so the first applied item's favorite is
                // copied exactly as for an unscaled row; other inheritance stays out.
                || (self.inherit_favorite && !exclusive_plain)
                || self.inherit_condition
                || self.inherit_ammunition
                || self.inherit_sharpness
                || self.is_head_part
                || self.inherit_head_condition
                || self.inherit_model_variation
                || self.copy_clothing
                || self.inherit_name
                || (self.inherit_food && !inherits_food)
                || self.inherit_weight
                || self.inherit_food_age
                || self.inherit_freezing_time
                || self.inherit_cooked)
            && self.alternatives.iter().all(|name| name != "*")
    }
}

#[derive(Clone, Debug)]
pub struct FluidInput {
    pub amount: f32,
    pub allowed: Vec<String>,
    pub categories: Vec<String>,
    pub any_fluid: bool,
    pub mode: FluidMatchMode,
    pub inherit_color: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FluidMatchMode {
    Exact,
    Primary,
    Mixture,
    Anything,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub kind: OutputKind,
    pub count: usize,
    pub keep_condition: bool,
    /// Stock `HasNoUses`: the created item's current uses are set to zero.
    pub no_uses: bool,
    /// Stock `IsBlunt`: a created item that has sharpness gets it set to zero, before inheritance.
    pub blunt: bool,
    /// Stock `HasOneUse`: the created item's current uses are set to one, before inheritance.
    pub one_use: bool,
    /// Stock `EquipSecondary;SetActivated`: stock's SetActivated branch only calls
    /// `setCurrentUses(0)` before inheritance (it sets no activation state), and the
    /// output is then equipped in the secondary hand.
    pub lit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputKind {
    Item(String),
    Mapper(String),
}

#[derive(Clone, Debug, Default)]
pub struct OutputMapper {
    pub default: Option<String>,
    pub patterns: Vec<(String, Vec<String>)>,
}

impl ResearchRecipe {
    pub fn can_be_researched(&self) -> bool {
        self.need_to_learn
            && !self.tags.iter().any(|tag| tag.eq_ignore_ascii_case("CannotBeResearched"))
    }
}

impl Recipe {
    /// Whether a second row's item of type `other` can still reach an output once another
    /// row of the same mapper holds `chosen`. Only mappers an output reads and that have no
    /// default constrain anything; there stock fails the whole mapping on a disagreement.
    pub fn mapper_partner_allows(&self, name: &str, chosen: &str, other: &str) -> bool {
        let used = self
            .outputs
            .iter()
            .any(|output| matches!(&output.kind, OutputKind::Mapper(n) if n == name));
        let Some(mapper) = self.mappers.get(name).filter(|m| used && m.default.is_none()) else {
            return true;
        };
        mapper.patterns.iter().any(|(_, pattern)| {
            let Some(at) = pattern.iter().position(|t| t == chosen) else {
                return false;
            };
            // A pattern with nothing left after `chosen` leaves the other row free.
            pattern.len() == 1
                || pattern.iter().enumerate().any(|(index, t)| index != at && t == other)
        })
    }

    pub fn output_type<'a>(
        &'a self,
        output: &'a Output,
        applied: &[Option<&str>],
    ) -> Option<&'a str> {
        let name = match &output.kind {
            OutputKind::Item(name) => return Some(name),
            OutputKind::Mapper(name) => name,
        };
        let mapper = self.mappers.get(name)?;
        for (result, pattern) in &mapper.patterns {
            let mut matched = vec![false; self.inputs.len()];
            let agrees = pattern.iter().all(|expected| {
                let slot = self.inputs.iter().enumerate().position(|(index, input)| {
                    !matched[index]
                        && input.mappers.contains(name)
                        && applied.get(index).copied().flatten() == Some(expected.as_str())
                });
                if let Some(index) = slot {
                    matched[index] = true;
                }
                slot.is_some()
            });
            if agrees {
                return Some(result);
            }
        }
        mapper.default.as_deref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Use,
    Destroy,
    Keep,
}

fn words(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(';')
        .map(str::trim)
        .filter(|word| !word.is_empty())
}

fn block<'a>(nodes: &'a [Node], kind: &str, id: &str) -> Option<&'a [Node]> {
    nodes.iter().find_map(|node| match node {
        Node::Block(key, name, nodes)
            if key.eq_ignore_ascii_case(kind) && name.eq_ignore_ascii_case(id) =>
        {
            Some(nodes.as_slice())
        }
        _ => None,
    })
}

fn item_row(node: &Node) -> Option<(usize, &str)> {
    item_row_counted(node, false)
}

/// `decimal` also accepts a whole-valued decimal count such as `2.0`, which stock reads as the
/// uses of a drainable or food row. Input rows use this form.
fn item_row_counted(node: &Node, decimal: bool) -> Option<(usize, &str)> {
    let Node::Line(line) = node else { return None };
    let (count, rest) = line
        .strip_prefix("item ")?
        .trim_start()
        .split_once(char::is_whitespace)?;
    let count = match count.parse() {
        Ok(count) => count,
        Err(_) if decimal => {
            let (whole, fraction) = count.split_once('.')?;
            if fraction.is_empty() || !fraction.bytes().all(|digit| digit == b'0') {
                return None;
            }
            whole.parse().ok()?
        }
        Err(_) => return None,
    };
    (1..=512).contains(&count).then_some((count, rest.trim()))
}

fn variable_item_row(node: &Node) -> Option<((usize, usize), &str)> {
    let Node::Line(line) = node else { return None };
    let (range, item) = line.strip_prefix("item variable[")?.split_once(']')?;
    let (minimum, maximum) = range.split_once(':')?;
    let minimum = minimum.parse::<usize>().ok()?;
    let maximum = maximum.parse::<usize>().ok()?;
    (minimum > 0 && minimum <= maximum && maximum <= 512)
        .then_some(((minimum, maximum), item.trim()))
}

/// Script versions hash the vanilla script ID and the full trimmed token,
/// retaining whitespace inside the token. The game's reader normalizes LF.
fn drying_script_versions(script: &str) -> HashMap<String, i64> {
    fn tokens(text: &str) -> impl Iterator<Item = &str> {
        let mut begin = 0;
        let mut depth = 0;
        text.char_indices().filter_map(move |(index, ch)| {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let token = text[begin..=index].trim();
                        begin = index + 1;
                        return Some(token);
                    }
                }
                _ => (),
            }
            None
        })
    }
    let mut result = HashMap::new();
    if script.contains("item variable[") || LEATHER_TAGS.iter().any(|tag| script.contains(tag)) {
        for module in tokens(script) {
            let Some((head, rest)) = module.split_once('{') else { continue };
            let Some(module) = head.strip_prefix("module ").map(str::trim) else { continue };
            for token in tokens(rest.strip_suffix('}').unwrap_or(rest)) {
                let Some((head, _)) = token.split_once('{') else { continue };
                let Some(name) = head.strip_prefix("craftRecipe ").map(str::trim) else { continue };
                if let Some(full) = qualified(module, name) {
                    let source = format!("{full}pz-vanilla{token}");
                    result.insert(full, stock_script_hash(source.as_bytes()));
                }
            }
        }
    }
    result
}

fn stock_script_hash(bytes: &[u8]) -> i64 {
    const MIX: u64 = 0xc6a4_a793_5bd1_e995;
    const SEED: u64 = -512_093_083i32 as u32 as u64;
    let mut hash = SEED ^ (bytes.len() as u64).wrapping_mul(MIX);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap()).wrapping_mul(MIX);
        hash ^= (word ^ (word >> 47)).wrapping_mul(MIX);
        hash = hash.wrapping_mul(MIX);
    }
    if !chunks.remainder().is_empty() {
        let mut tail = [0; 8];
        tail[..chunks.remainder().len()].copy_from_slice(chunks.remainder());
        hash ^= u64::from_le_bytes(tail);
        hash = hash.wrapping_mul(MIX);
    }
    hash = (hash ^ (hash >> 47)).wrapping_mul(MIX);
    (hash ^ (hash >> 47)) as i64
}

fn drying_recipe(module: &str, nodes: &[Node], script_version: i64) -> Option<DryingRecipe> {
    let tag = attribute(nodes, "Tags")?;
    if LEATHER_TAGS.contains(&tag) {
        return leather_drying_recipe(module, nodes, tag, script_version);
    }
    if !matches!(tag, "DryingRackGrain" | "DryingRackHerb") {
        return None;
    }
    let [input] = block(nodes, "inputs", "")? else { return None };
    let [output] = block(nodes, "outputs", "")? else { return None };
    let ((minimum, maximum), input) = variable_item_row(input)?;
    let (input, flags) = input.strip_prefix('[')?.split_once(']')?;
    // Herb rows author the whole-stack destroy contract with or without the redundant flags.
    if !matches!(flags.trim(), "" | "mode:destroy" | "flags[ItemCount] mode:destroy") {
        return None;
    }
    let (output_range, output) = variable_item_row(output)?;
    if output_range != (minimum, maximum) {
        return None;
    }
    let seconds = attribute(nodes, "time")?.parse().ok()?;
    if seconds <= 0 {
        return None;
    }
    Some(DryingRecipe {
        seconds,
        tag: tag.to_owned(),
        input: qualified(module, input)?,
        output: qualified(module, output)?,
        minimum,
        maximum,
        overlays: words(attribute(nodes, "overlayStyle")?).map(str::to_owned).collect(),
        script_version,
        pairs: vec![(qualified(module, input)?, qualified(module, output)?)],
        overlay_inputs: Vec::new(),
        overlay_default: None,
    })
}

const LEATHER_TAGS: [&str; 3] = ["DryLeatherLarge", "DryLeatherMedium", "DryLeatherSmall"];

/// `item 1 tags[..] mappers[M] overlayMapper` consumed into `item 1 mapper:M`.
fn leather_drying_recipe(
    module: &str,
    nodes: &[Node],
    tag: &str,
    script_version: i64,
) -> Option<DryingRecipe> {
    let [Node::Line(input)] = block(nodes, "inputs", "")? else { return None };
    let [Node::Line(output)] = block(nodes, "outputs", "")? else { return None };
    let (_, rest) = input.strip_prefix("item 1 tags[")?.split_once(']')?;
    let name = rest.trim().strip_prefix("mappers[")?.strip_suffix("] overlayMapper")?;
    if output.trim() != format!("item 1 mapper:{name}") {
        return None;
    }
    let seconds = attribute(nodes, "time")?.parse().ok().filter(|&seconds| seconds > 0)?;
    let entries = |rows: &[Node]| -> Vec<(String, String)> {
        rows.iter()
            .filter_map(|node| match node {
                Node::Attribute(key, value) => Some((key.clone(), value.clone())),
                _ => None,
            })
            .collect()
    };
    let mut pairs = Vec::new();
    for (dry, wet) in entries(block(nodes, "itemMapper", name)?) {
        pairs.push((qualified(module, &wet)?, qualified(module, &dry)?));
    }
    let mut overlay_default = None;
    let mut overlay_inputs = Vec::new();
    for (key, style) in entries(block(nodes, "overlayMapper", "")?) {
        if key == "default" {
            overlay_default = Some(style);
        } else {
            overlay_inputs.push((qualified(module, &key)?, style));
        }
    }
    (!pairs.is_empty()).then_some(DryingRecipe {
        seconds,
        tag: tag.to_owned(),
        input: pairs[0].0.clone(),
        output: pairs[0].1.clone(),
        minimum: 1,
        maximum: 1,
        overlays: Vec::new(),
        script_version,
        pairs,
        overlay_inputs,
        overlay_default,
    })
}

#[test]
fn installed_dry_corn_uses_paired_variable_counts_and_game_seconds() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let catalog = Catalog::load(&assets);
    let recipe = &catalog.drying_recipes["Base.DryCorn"];
    assert_eq!(recipe.seconds, 172_800);
    assert_eq!(recipe.tag, "DryingRackGrain");
    assert_eq!(recipe.input, "Base.Corn");
    assert_eq!(recipe.output, "Base.CornSeed");
    assert_eq!((recipe.minimum, recipe.maximum), (1, 20));
    assert_eq!(recipe.overlays, ["Corn"]);
    assert_eq!(recipe.script_version, 4_813_959_536_840_478_387);
    assert_eq!(catalog.drying_anchors["vegetation_drying_01_17"], recipe.tag);
    assert!(!catalog.drying_anchors.contains_key("vegetation_drying_01_19"));
    assert!(!catalog.recipes.contains_key("Base.DryCorn"));
}

#[test]
fn installed_leather_racks_keep_authored_mappers_overlays_and_duration() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let catalog = Catalog::load(&assets);
    let entities = fs::read_to_string(assets.join(
        "scripts/generated/entities/animals/workstations/entity_leather_prep.txt",
    ))
    .unwrap();
    for (name, tag, pairs, anchor, capacity, anim) in [
        ("DryLargeLeather", "DryLeatherLarge", 5, "crafted_05_81", 1, "Untie_High"),
        ("DryMediumLeather", "DryLeatherMedium", 5, "crafted_05_108", 1, "Untie_Mid"),
        ("DrySmallLeather", "DryLeatherSmall", 11, "crafted_05_74", 1, "Untie_Low"),
    ] {
        let recipe = &catalog.drying_recipes[&format!("Base.{name}")];
        assert_eq!((recipe.seconds, recipe.tag.as_str(), recipe.pairs.len()), (604_800, tag, pairs));
        assert_eq!((recipe.minimum, recipe.maximum), (1, 1));
        assert_eq!(catalog.drying_anchors[anchor], tag);
        let logic = &catalog.drying_logic[tag];
        assert_eq!((logic.capacity, logic.anim.as_str()), (capacity, anim));
        assert!(!catalog.recipes.contains_key(&format!("Base.{name}")));
        // Every mapped input resolves to a style the rack entity actually authors.
        for (input, _) in &recipe.pairs {
            let style = recipe.overlay_for(input).unwrap();
            assert!(entities.contains(&format!("style {style}")), "{name} {input} {style}");
        }
    }
    let large = &catalog.drying_recipes["Base.DryLargeLeather"];
    assert_eq!(large.output_for("Base.CowLeather_Angus_Fur_Tan_Wet"), Some("Base.CowLeather_Angus_Fur_Tan"));
    assert_eq!(large.overlay_for("Base.CowLeather_Angus_Fur_Tan_Wet"), Some("AngusLeather"));
    // Authored quirk: medium deer has an itemMapper entry but no overlayMapper entry, so the
    // default style applies; likewise small calf hides share the default.
    let medium = &catalog.drying_recipes["Base.DryMediumLeather"];
    assert_eq!(medium.overlay_for("Base.DeerLeather_Fur_Tan_Wet"), Some("MediumLeather"));
    assert_eq!(medium.overlay_for("Base.PigLeather_Black_Fur_Tan_Wet"), Some("PigBlackLeather"));
    let small = &catalog.drying_recipes["Base.DrySmallLeather"];
    assert_eq!(small.overlay_for("Base.LambLeather_Fur_Tan_Wet"), Some("LambLeather"));
    assert_eq!(small.overlay_for("Base.RaccoonLeather_Grey_Fur_Tan_Wet"), Some("DeerLeather"));
}

#[test]
fn decimal_input_counts_use_whole_number_grammar() {
    let row = |text: &str| Node::Line(text.to_owned());
    for (text, decimal) in [("item 2.0 tags[base:vinegar]", Some(2)), ("item 1.0 [Base.Salt]", Some(1)), ("item 3 [Base.Salt]", Some(3)),
        ("item 2.00 [Base.Salt]", Some(2))]
    {
        assert_eq!(item_row_counted(&row(text), true).map(|(count, _)| count), decimal, "{text}");
    }
    // Output counts still use the integer form.
    assert!(item_row(&row("item 2.0 tags[base:vinegar]")).is_none());
    assert!(item_row(&row("item 5.0 [Base.TobaccoChewing]")).is_none());
    assert_eq!(item_row(&row("item 2 [Base.Salt]")).map(|(count, _)| count), Some(2));
    // Fractions, signs, exponents and out-of-range counts are never accepted.
    for text in ["item 2.5 [Base.Salt]", "item 0.0 [Base.Salt]", "item -1.0 [Base.Salt]", "item 2. [Base.Salt]",
        "item .0 [Base.Salt]", "item 1e1 [Base.Salt]", "item 513.0 [Base.Salt]", "item 2.0.0 [Base.Salt]"]
    {
        assert!(item_row_counted(&row(text), true).is_none(), "{text}");
    }
}

fn parse_evolved_recipe(module: &str, name: &str, nodes: &[Node]) -> Option<EvolvedRecipe> {
    let enabled = |field| attribute(nodes, field) == Some("true");
    Some(EvolvedRecipe {
        template: attribute(nodes, "Template").unwrap_or(name).to_owned(),
        base: qualified(module, attribute(nodes, "BaseItem")?)?,
        result: qualified(module, attribute(nodes, "ResultItem")?)?,
        max_ingredients: attribute(nodes, "MaxItems")?.parse().ok()?,
        // Stock sets this from the presence of the key.
        cookable: attribute(nodes, "Cookable").is_some(),
        allow_cooked_base: enabled("AddIngredientIfCooked"),
        allow_frozen: enabled("AllowFrozenItem"),
        allow_spice_first: enabled("CanAddSpicesEmpty"),
        minimum_water: attribute(nodes, "MinimumWater").unwrap_or("0").parse().ok()?,
    })
}

fn qualified(module: &str, item: &str) -> Option<String> {
    if item.is_empty()
        || !item
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
    {
        return None;
    }
    Some(if item.contains('.') {
        item.to_owned()
    } else {
        format!("{module}.{item}")
    })
}

fn input(module: &str, node: &Node, jar: bool) -> Result<Input, Rejection> {
    let bad = || malformed("input row", node);
    // Stock parses item amounts as floats. Exactly integral amounts use the
    // same deduction path regardless of how the recipe spells the count.
    let (count, value) = item_row_counted(node, true).ok_or_else(bad)?;
    let tags = value.starts_with("tags[");
    let (items, options) = value
        .strip_prefix("tags")
        .unwrap_or(value)
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .ok_or_else(bad)?;
    let mut alternatives = Vec::new();
    let mut amounts = Vec::new();
    for word in words(items) {
        if (tags && word.contains(':')) || (!tags && items == "*") {
            alternatives.push(word.to_owned());
            amounts.push(count);
        } else if let Some((amount, name)) = word.split_once(':').filter(|_| !tags) {
            // Stock splits `N:Item` and keeps N as that alternative's own amount.
            let amount: usize = amount.parse().map_err(|_| bad())?;
            if !(1..=512).contains(&amount) {
                return Err(bad());
            }
            alternatives.push(qualified(module, name).ok_or_else(bad)?);
            amounts.push(amount);
        } else {
            alternatives.push(qualified(module, word).ok_or_else(bad)?);
            amounts.push(count);
        }
    }
    if alternatives.is_empty() {
        return Err(bad());
    }
    let mut result = Input {
        count,
        alternatives,
        tags,
        mode: Mode::Use,
        item_count: false,
        allow_favorite: false,
        allow_broken: false,
        require_damaged: false,
        require_undamaged: false,
        require_sharpenable: false,
        require_not_empty: false,
        require_not_full: false,
        require_full: false,
        item_is_fluid: false,
        inherit_uses: false,
        inherit_uses_and_empty: false,
        require_empty: false,
        allow_frozen: false,
        allow_rotten: false,
        require_cooked: false,
        require_uncooked: false,
        inherit_color: false,
        inherit_favorite: false,
        inherit_equipped: false,
        inherit_condition: false,
        inherit_ammunition: false,
        inherit_sharpness: false,
        is_head_part: false,
        inherit_head_condition: false,
        inherit_model_variation: false,
        copy_clothing: false,
        require_not_worn: false,
        inherit_name: false,
        inherit_food: false,
        inherit_weight: false,
        inherit_food_age: false,
        inherit_freezing_time: false,
        inherit_cooked: false,
        wear_multiplier: None,
        sharpness_check: false,
        require_not_dull: false,
        research_input: false,
        dont_replace: false,
        is_exclusive: false,
        require_sealed: false,
        unseal: false,
        amounts,
        mappers: Vec::new(),
        fluid: None,
        io_index: 0,
    };
    // Unsupported flags are collected so diagnostics list every one of them.
    let mut unsupported: Vec<&str> = Vec::new();
    for option in options.split_whitespace() {
        match option {
            "mode:keep" => result.mode = Mode::Keep,
            "mode:destroy" => result.mode = Mode::Destroy,
            "mode:consume" => (),
            _ if option.starts_with("mappers[") => {
                let names = option
                    .strip_prefix("mappers[")
                    .and_then(|s| s.strip_suffix(']'))
                    .ok_or_else(|| Rejection::UnsupportedInputOption(option.to_owned()))?;
                result.mappers.extend(words(names).map(str::to_owned));
            }
            _ => {
                let flags = option
                    .strip_prefix("flags[")
                    .and_then(|s| s.strip_suffix(']'))
                    .ok_or_else(|| Rejection::UnsupportedInputOption(option.to_owned()))?;
                for flag in words(flags) {
                    match flag {
                        "ItemCount" => result.item_count = true,
                        "AllowFavorite" => result.allow_favorite = true,
                        "AllowDestroyedItem" => result.allow_broken = true,
                        "IsDamaged" => result.require_damaged = true,
                        "IsUndamaged" => result.require_undamaged = true,
                        "IsSharpenable" => result.require_sharpenable = true,
                        "NotEmpty" => result.require_not_empty = true,
                        "NotFull" => result.require_not_full = true,
                        "IsFull" => result.require_full = true,
                        "ItemIsFluid" => result.item_is_fluid = true,
                        "InheritUses" => result.inherit_uses = true,
                        "InheritUsesAndEmpty" => result.inherit_uses_and_empty = true,
                        "IsEmpty" => result.require_empty = true,
                        "AllowFrozenItem" => result.allow_frozen = true,
                        "AllowRottenItem" => result.allow_rotten = true,
                        "IsCookedFoodItem" => result.require_cooked = true,
                        "IsUncookedFoodItem" => result.require_uncooked = true,
                        "InheritColor" => result.inherit_color = true,
                        "InheritFavorite" => result.inherit_favorite = true,
                        "InheritEquipped" => result.inherit_equipped = true,
                        "InheritCondition" => result.inherit_condition = true,
                        "InheritAmmunition" => result.inherit_ammunition = true,
                        "InheritSharpness" => result.inherit_sharpness = true,
                        "IsHeadPart" => result.is_head_part = true,
                        "InheritHeadCondition" => result.inherit_head_condition = true,
                        "InheritWeight" => result.inherit_weight = true,
                        "IsNotWorn" => result.require_not_worn = true,
                        "InheritModelVariation" => result.inherit_model_variation = true,
                        "CopyClothing" => result.copy_clothing = true,
                        "InheritName" => result.inherit_name = true,
                        "InheritFood" => result.inherit_food = true,
                        "InheritFoodAge" => result.inherit_food_age = true,
                        "InheritFreezingTime" => result.inherit_freezing_time = true,
                        "InheritCooked" => result.inherit_cooked = true,
                        "MayDegradeHeavy"
                        | "MayDegrade"
                        | "MayDegradeLight"
                        | "MayDegradeVeryLight" => {
                            let multiplier = tool_wear_multiplier(flag)
                                .ok_or_else(|| Rejection::UnsupportedInputFlag(flag.to_owned()))?;
                            result.wear_multiplier = Some(
                                result
                                    .wear_multiplier
                                    .map_or(multiplier, |old| old.min(multiplier)),
                            );
                        }
                        "SharpnessCheck" => result.sharpness_check = true,
                        "IsNotDull" => result.require_not_dull = true,
                        "ResearchInput" => result.research_input = true,
                        "DontReplace" => result.dont_replace = true,
                        "IsExclusive" => result.is_exclusive = true,
                        "IsSealed" => result.require_sealed = true,
                        "Unseal" => result.unseal = true,
                        // Stock declares NoBrokenItems but never reads it; broken
                        // items are already excluded unless AllowDestroyedItem is set.
                        "NoBrokenItems" => (),
                        // This catalog executes in stock Handcraft mode, including at benches.
                        "Prop1" | "Prop2" | "DontPutBack" | "HandcraftOnly" => (),
                        _ => unsupported.push(flag),
                    }
                }
            }
        }
    }
    if !unsupported.is_empty() {
        return Err(Rejection::UnsupportedInputFlag(unsupported.join(",")));
    }
    // MakeJar's produce row does not declare `IsExclusive`, so stock accumulates the row amount
    // across alternatives and mixed produce is allowed. Its consumed items are whole, counted and
    // destroyed, so it is admitted with the exclusive-row combination of mapper, count and destroy.
    let jar_produce = jar
        && result.is_scaled()
        && !result.tags
        && result.mode == Mode::Destroy
        && result.item_count
        && result.inherit_food
        && !result.mappers.is_empty()
        && result.fluid.is_none();
    if result.is_scaled() {
        if !result.plain_scaled(jar_produce) {
            return Err(Rejection::Constraint(
                "per-alternative amounts need a plain consumed item row",
            ));
        }
        if result.demand_slots() > MAX_ROW_SLOTS {
            return Err(Rejection::Constraint("per-alternative amounts are too fine"));
        }
    }
    Ok(result)
}

fn fluid_input(node: &Node) -> Result<FluidInput, Rejection> {
    let bad = || malformed("fluid input", node);
    let Node::Line(line) = node else { return Err(bad()) };
    let mut tokens = line.strip_prefix("-fluid ").ok_or_else(bad)?.split_whitespace();
    let amount: f32 = tokens.next().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
    if !amount.is_finite() || amount <= 0.0 {
        return Err(bad());
    }
    let mut result = FluidInput {
        amount,
        allowed: Vec::new(),
        categories: Vec::new(),
        any_fluid: false,
        mode: FluidMatchMode::Exact,
        inherit_color: false,
    };
    for token in tokens {
        if let Some(mode) = token.strip_prefix("mode:") {
            result.mode = match mode.to_ascii_lowercase().as_str() {
                "exact" => FluidMatchMode::Exact,
                "primary" => FluidMatchMode::Primary,
                "mixture" => FluidMatchMode::Mixture,
                "anything" => FluidMatchMode::Anything,
                _ => return Err(bad()),
            };
        } else if token == "flags[InheritColor]" {
            result.inherit_color = true;
        } else if let Some(names) = token.strip_prefix("categories[").and_then(|s| s.strip_suffix(']')) {
            result.categories.extend(words(names).map(str::to_owned));
        } else {
            let names = token
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or_else(bad)?;
            for name in words(names) {
                if name == "*" {
                    result.any_fluid = true;
                } else {
                    result.allowed.push(name.to_owned());
                }
            }
        }
    }
    if result.any_fluid {
        result.allowed.clear();
        result.categories.clear();
    }
    Ok(result)
}

fn recipe_inputs(module: &str, nodes: &[Node], io_start: usize, jar: bool) -> Result<Vec<Input>, Rejection> {
    let mut inputs: Vec<Input> = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    for (io_index, node) in nodes.iter().enumerate() {
        if matches!(node, Node::Line(line) if line.starts_with("-fluid ")) {
            let parent = inputs
                .last_mut()
                .ok_or(Rejection::Constraint("fluid row without a parent item"))?;
            if parent.count != 1 || parent.fluid.is_some() || parent.is_scaled() {
                return Err(Rejection::Constraint(
                    "fluid parent must be a single item with one fluid row",
                ));
            }
            // Stock normalizes non-destroy parent items to Keep during
            // script initialization. This also controls favorite eligibility
            // and excludes the vessel from consumed-item provenance.
            if parent.mode != Mode::Destroy {
                parent.mode = Mode::Keep;
            }
            parent.fluid = Some(fluid_input(node)?);
        } else {
            match input(module, node, jar) {
                Ok(mut parent) => {
                    parent.io_index = io_start + io_index;
                    inputs.push(parent);
                }
                // Keep scanning so every unsupported flag in the recipe is reported.
                Err(Rejection::UnsupportedInputFlag(flags)) => unsupported.push(flags),
                Err(other) => return Err(other),
            }
        }
    }
    if !unsupported.is_empty() {
        return Err(Rejection::UnsupportedInputFlag(unsupported.join(",")));
    }
    if inputs
        .iter()
        .any(|parent| parent.alternatives == ["*"] && parent.fluid.is_none() && !parent.item_is_fluid)
    {
        return Err(Rejection::Constraint("wildcard input requires a fluid"));
    }
    Ok(inputs)
}

fn item_mapper(module: &str, nodes: &[Node]) -> Result<OutputMapper, Rejection> {
    let mut mapper = OutputMapper::default();
    for node in nodes {
        let bad = || malformed("item mapper row", node);
        let Node::Attribute(result, pattern) = node else {
            return Err(bad());
        };
        if result.eq_ignore_ascii_case("default") {
            mapper.default = Some(qualified(module, pattern).ok_or_else(bad)?);
        } else {
            let inputs = words(pattern)
                .map(|item| qualified(module, item))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(bad)?;
            if inputs.is_empty() {
                return Err(bad());
            }
            mapper
                .patterns
                .push((qualified(module, result).ok_or_else(bad)?, inputs));
        }
    }
    if mapper.default.is_some() || !mapper.patterns.is_empty() {
        Ok(mapper)
    } else {
        Err(Rejection::Constraint("item mapper has no entries"))
    }
}

fn research_recipe(nodes: &[Node]) -> Result<ResearchRecipe, Rejection> {
    let time = attribute(nodes, "time")
        .and_then(|value| value.parse().ok())
        .ok_or(Rejection::Missing("time"))?;
    if !(1..=10000).contains(&time) {
        return Err(Rejection::Constraint("time outside 1..=10000"));
    }
    let skill_list = |key: &'static str| {
        words(attribute(nodes, key).unwrap_or(""))
            .map(|entry| {
                let (skill, level) = entry.split_once(':')?;
                Some((skill.to_owned(), level.parse().ok()?))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(Rejection::Missing(key))
    };
    let skills = skill_list("SkillRequired")?;
    Ok(ResearchRecipe {
        time,
        tags: words(attribute(nodes, "Tags").unwrap_or(""))
            .map(str::to_owned)
            .collect(),
        skills,
        need_to_learn: attribute(nodes, "NeedToBeLearn")
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        meta_recipe: attribute(nodes, "MetaRecipe").map(str::to_owned),
        auto_learn_any: skill_list("AutoLearnAny")?,
        auto_learn_all: skill_list("AutoLearnAll")?,
        research_skill: attribute(nodes, "ResearchSkillLevel").and_then(|value| value.parse().ok()),
        research_any: words(attribute(nodes, "ResearchAny").unwrap_or(""))
            .map(str::to_owned)
            .collect(),
        research_all: words(attribute(nodes, "ResearchAll").unwrap_or(""))
            .map(str::to_owned)
            .collect(),
    })
}

fn recipe(module: &str, nodes: &[Node], metadata: &ResearchRecipe) -> Result<Recipe, Rejection> {
    // Reject script features whose gameplay semantics are not implemented.
    const ATTRIBUTES: &[&str] = &[
        "time",
        "Icon",
        "OnCreate",
        "OnTest",
        "timedAction",
        "Tags",
        "category",
        // Presentation-only grouping (client CraftRecipeListNodeCollection); no input effect.
        "recipeGroup",
        "Tooltip",
        "SkillRequired",
        "xpAward",
        "NeedToBeLearn",
        "MetaRecipe",
        "AutoLearnAny",
        "AutoLearnAll",
        "ResearchSkillLevel",
        "ResearchAny",
        "ResearchAll",
        "AllowBatchCraft", // Each supported timed action completes one craft.
    ];
    for node in nodes {
        match node {
            // The tanning barrel's overlay style is presentation on the bench; the craft itself is
            // an ordinary bench recipe, so only that one authored pairing is admitted.
            Node::Attribute(key, value)
                if key.eq_ignore_ascii_case("overlayStyle")
                    && value == "Leather"
                    && attribute(nodes, "Tags") == Some("TanLeather") => {}
            Node::Attribute(key, _) if !ATTRIBUTES.iter().any(|name| key.eq_ignore_ascii_case(name)) => {
                return Err(Rejection::UnsupportedAttribute(key.clone()));
            }
            Node::Block(kind, name, _) => {
                let unsupported = if kind.eq_ignore_ascii_case("itemMapper") {
                    name.is_empty()
                } else {
                    !name.is_empty() || !matches!(kind.as_str(), "inputs" | "outputs")
                };
                if unsupported {
                    return Err(Rejection::UnsupportedBlock { kind: kind.clone(), name: name.clone() });
                }
            }
            Node::Line(line) => return Err(Rejection::UnsupportedLine(line.clone())),
            Node::Attribute(..) => {}
        }
    }
    let xp: Vec<_> = words(attribute(nodes, "xpAward").unwrap_or(""))
        .map(|entry| {
            let (skill, amount) = entry.split_once(':')?;
            let amount: f32 = amount.parse().ok()?;
            (amount.is_finite() && amount >= 0.0).then_some((skill.to_owned(), amount))
        })
        .collect::<Option<_>>()
        .ok_or(Rejection::Missing("valid xpAward"))?;
    let io_start = nodes
        .iter()
        .take_while(|node| !matches!(node, Node::Block(kind, _, _) if kind == "inputs"))
        .filter_map(|node| match node {
            Node::Block(kind, _, rows) if kind == "outputs" => Some(rows.len()),
            _ => None,
        })
        .sum();
    let inputs = recipe_inputs(
        module,
        block(nodes, "inputs", "").ok_or(Rejection::Missing("inputs block"))?,
        io_start,
        attribute(nodes, "OnCreate") == Some("RecipeCodeOnCreate.makeJar"),
    )?;
    let purify_water = attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.purifyWater");
    let cut_fillet = match attribute(nodes, "OnTest") {
        None => false,
        Some("RecipeCodeOnTest.cutFillet") => true,
        Some("RecipeCodeOnTest.cutFish")
            if attribute(nodes, "OnCreate") == Some("RecipeCodeOnCreate.cutFish") => false,
        Some("RecipeCodeOnTest.scratchTicket")
            if attribute(nodes, "OnCreate") == Some("RecipeCodeOnCreate.scratchTicket") => false,
        Some("RecipeCodeOnTest.purifyWater" | "RecipeCodeOnTest.copyKey"
            | "RecipeCodeOnTest.haveOxygenTank" | "RecipeCodeOnTest.noOxygenTank"
            | "RecipeCodeOnTest.haveFilter" | "RecipeCodeOnTest.noFilter"
            | "RecipeCodeOnTest.genericPacking" | "RecipeCodeOnTest.breakGlass"
            | "RecipeCodeOnTest.hotFluidContainer") => false,
        Some("RecipeCodeOnTest.canAddToPack")
            if attribute(nodes, "OnCreate") == Some("RecipeCodeOnCreate.addToPack") => false,
        Some("RecipeCodeOnTest.openFire")
            if attribute(nodes, "OnCreate") == Some("RecipeCodeOnCreate.fireHardenSpear") => false,
        Some(value) => {
            return Err(Rejection::UnsupportedCallback { attribute: "OnTest", value: value.to_owned() })
        }
    };
    let create = attribute(nodes, "OnCreate");
    // genericPacking only tests items, so it is admitted alone (stack_items, PackCigaretteCarton)
    // or paired with placeInBox. Any other OnCreate next to it stays unsupported.
    let generic_packing = attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.genericPacking");
    let packing = match (create, generic_packing) {
        (Some("RecipeCodeOnCreate.placeInBox"), true) => Some(Packing::Place),
        (Some("RecipeCodeOnCreate.unpackBox"), false) => Some(Packing::Unpack),
        (Some("RecipeCodeOnCreate.placeInBox"), false) => {
            return Err(Rejection::Constraint("placeInBox OnCreate and genericPacking OnTest must be paired"))
        }
        (None, true) => None,
        (_, true) => {
            return Err(Rejection::UnsupportedCallback {
                attribute: "OnTest",
                value: "RecipeCodeOnTest.genericPacking".to_owned(),
            })
        }
        _ => None,
    };
    let copy_key = create == Some("RecipeCodeOnCreate.copyKey");
    let battery_salvage = match create {
        Some("RecipeCodeOnCreate.dismantleFlashlight") => Some(BatterySalvage::Flashlight),
        Some("RecipeCodeOnCreate.dismantleMiscElectronics") => Some(BatterySalvage::MiscElectronics),
        _ => None,
    };
    let battery_insert = create == Some("RecipeCodeOnCreate.torchBatteryInsert");
    let dismantle_electronics = create == Some("RecipeCodeOnCreate.dismantleElectronics");
    let radio_craft = create == Some("RecipeCodeOnCreate.radioCraft");
    let smelt_uses = match create {
        Some("RecipeCodeOnCreate.smeltIronOrSteelSmall") => Some(1),
        Some("RecipeCodeOnCreate.smeltIronOrSteelMedium") => Some(2),
        Some("RecipeCodeOnCreate.smeltIronOrSteelMediumPlus") => Some(3),
        Some("RecipeCodeOnCreate.smeltIronOrSteelLarge") => Some(4),
        Some("RecipeCodeOnCreate.smeltIronOrSteelIngot") => Some(12),
        _ => None,
    };
    let refill = match create {
        Some("RecipeCodeOnCreate.refillHurricaneLantern") => Some(Refill::Lantern),
        Some("RecipeCodeOnCreate.refillBlowTorch") => Some(Refill::BlowTorch),
        _ => None,
    };
    let lighter_refill = match create {
        Some("RecipeCodeOnCreate.refillLighter") => Some(LighterRefill::Fluid),
        Some("RecipeCodeOnCreate.refillLighterGasoline") => Some(LighterRefill::Gasoline),
        _ => None,
    };
    let oxygen_tank = match (create, attribute(nodes, "OnTest")) {
        (Some("RecipeCodeOnCreate.addOxygenTank"), Some("RecipeCodeOnTest.noOxygenTank")) => Some(OxygenTank::Add),
        (Some("RecipeCodeOnCreate.removeOxygenTank"), Some("RecipeCodeOnTest.haveOxygenTank")) => Some(OxygenTank::Remove),
        (Some("RecipeCodeOnCreate.addOxygenTank" | "RecipeCodeOnCreate.removeOxygenTank"), _)
        | (_, Some("RecipeCodeOnTest.haveOxygenTank" | "RecipeCodeOnTest.noOxygenTank")) => {
            return Err(Rejection::Constraint("oxygen tank OnCreate and OnTest must be paired"));
        }
        _ => None,
    };
    let gas_filter = match (create, attribute(nodes, "OnTest")) {
        (Some("RecipeCodeOnCreate.addGasFilter"), Some("RecipeCodeOnTest.noFilter")) => Some(GasFilter::Add),
        (Some("RecipeCodeOnCreate.removeGasFilter"), Some("RecipeCodeOnTest.haveFilter")) => Some(GasFilter::Remove),
        (Some("RecipeCodeOnCreate.addGasFilter" | "RecipeCodeOnCreate.removeGasFilter"), _)
        | (_, Some("RecipeCodeOnTest.haveFilter" | "RecipeCodeOnTest.noFilter")) => {
            return Err(Rejection::Constraint("gas filter OnCreate and OnTest must be paired"));
        }
        _ => None,
    };
    let rag_filter_life = create == Some("RecipeCodeOnCreate.assignRagFilterLife");
    let add_to_pack = create == Some("RecipeCodeOnCreate.addToPack");
    if copy_key != (attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.copyKey")) {
        return Err(Rejection::Constraint("copyKey OnCreate and OnTest must be paired"));
    }
    let open_water_can = matches!(create,
        Some("RecipeCodeOnCreate.openWaterCan" | "RecipeCodeOnCreate.openWaterCanKnife"));
    let open_can_with_knife = matches!(create,
        Some("RecipeCodeOnCreate.openCan" | "RecipeCodeOnCreate.openWaterCanKnife" | "RecipeCodeOnCreate.openDentedCanKnife"));
    let unlabeled_can = match create {
        Some("RecipeCodeOnCreate.openMysteryCan") => Some(UnlabeledCan::Mystery),
        Some("RecipeCodeOnCreate.openDentedCan" | "RecipeCodeOnCreate.openDentedCanKnife") => Some(UnlabeledCan::Dented),
        _ => None,
    };
    let log_stack = match create {
        Some("RecipeCodeOnCreate.createLogStack") => Some(LogStack::Create),
        Some("RecipeCodeOnCreate.splitLogStack") => Some(LogStack::Split),
        _ => None,
    };
    if purify_water != (create == Some("RecipeCodeOnCreate.purifyWater")) {
        return Err(Rejection::Constraint("purifyWater OnCreate and OnTest must be paired"));
    }
    let (make_milk_from_powder, open_and_eat, make_coffee, minor_condition, make_sushi, fixing_factor) = match create {
        Some(_) if open_can_with_knife => (false, false, false, false, false, None),
        None | Some("RecipeCodeOnCreate.purifyWater" | "RecipeCodeOnCreate.createLogStack" | "RecipeCodeOnCreate.splitLogStack" | "RecipeCodeOnCreate.openWaterCan" | "RecipeCodeOnCreate.openMysteryCan" | "RecipeCodeOnCreate.openDentedCan") => (false, false, false, false, false, None),
        Some("RecipeCodeOnCreate.openAndEat") => (false, true, false, false, false, None),
        Some("RecipeCodeOnCreate.makeCoffee") => (false, false, true, false, false, None),
        Some("RecipeCodeOnCreate.genericFixing") => (false, false, false, false, false, Some(1)),
        Some("RecipeCodeOnCreate.genericBetterFixing") => (false, false, false, false, false, Some(2)),
        Some("RecipeCodeOnCreate.genericEvenBetterFixing") => (false, false, false, false, false, Some(3)),
        Some("RecipeCodeOnCreate.makeSushi") => (false, false, false, false, true, None),
        Some("RecipeCodeOnCreate.copyKey" | "RecipeCodeOnCreate.dismantleFlashlight"
            | "RecipeCodeOnCreate.dismantleMiscElectronics" | "RecipeCodeOnCreate.torchBatteryInsert"
            | "RecipeCodeOnCreate.dismantleElectronics" | "RecipeCodeOnCreate.radioCraft"
            | "RecipeCodeOnCreate.refillHurricaneLantern" | "RecipeCodeOnCreate.refillBlowTorch"
            | "RecipeCodeOnCreate.refillLighter" | "RecipeCodeOnCreate.refillLighterGasoline"
            | "RecipeCodeOnCreate.addOxygenTank" | "RecipeCodeOnCreate.removeOxygenTank"
            | "RecipeCodeOnCreate.addGasFilter" | "RecipeCodeOnCreate.removeGasFilter"
            | "RecipeCodeOnCreate.assignRagFilterLife" | "RecipeCodeOnCreate.sharpenBlade"
            | "RecipeCodeOnCreate.sharpenBladeGrindstone" | "RecipeCodeOnCreate.ripClothing"
            | "RecipeCodeOnCreate.pickAramidThread" | "RecipeCodeOnCreate.scrapJewellery"
            | "RecipeCodeOnCreate.fixFishingRope" | "RecipeCodeOnCreate.dismantleFishingNet"
            | "RecipeCodeOnCreate.knappFlake"
            | "RecipeCodeOnCreate.drawRandomCard" | "RecipeCodeOnCreate.rollDice"
            | "RecipeCodeOnCreate.scratchTicket"
            | "RecipeCodeOnCreate.inheritColorFromMaterial"
            | "RecipeCodeOnCreate.carveSpear" | "RecipeCodeOnCreate.slightlyMoreDurable"
            | "RecipeCodeOnCreate.dismantleSpear"
            | "RecipeCodeOnCreate.fireHardenSpear"
            | "RecipeCodeOnCreate.untieHeadband" | "RecipeCodeOnCreate.sewHideJacket"
            | "RecipeCodeOnCreate.setEcruColor"
            | "RecipeCodeOnCreate.smeltIronOrSteelSmall" | "RecipeCodeOnCreate.smeltIronOrSteelMedium"
            | "RecipeCodeOnCreate.smeltIronOrSteelMediumPlus" | "RecipeCodeOnCreate.smeltIronOrSteelLarge"
            | "RecipeCodeOnCreate.smeltIronOrSteelIngot"
            | "RecipeCodeOnCreate.replaceSawBlade" | "RecipeCodeOnCreate.inheritFoodDisplayName"
            | "RecipeCodeOnCreate.name_muffins" | "RecipeCodeOnCreate.inheritFoodNameBowl"
            | "RecipeCodeOnCreate.cutChicken" | "RecipeCodeOnCreate.cutSmallAnimal"
            | "RecipeCodeOnCreate.cutFish" | "RecipeCodeOnCreate.sliceAnimalHead"
            | "RecipeCodeOnCreate.makeOmelette" | "RecipeCodeOnCreate.openMacAndCheese"
            | "RecipeCodeOnCreate.makeJar" | "RecipeCodeOnCreate.applyLidCondition"
            | "RecipeCodeOnCreate.placeItemTypeInBox" | "RecipeCodeOnCreate.unpackItemTypeFromBox"
            | "RecipeCodeOnCreate.placeInBox" | "RecipeCodeOnCreate.unpackBox"
            | "RecipeCodeOnCreate.addToPack") => {
            (false, false, false, false, false, None)
        }
        Some("RecipeCodeOnCreate.shotgunSawnoff")
            if inputs.iter().any(|row| row.inherit_ammunition) =>
        {
            (false, false, false, false, false, None)
        }
        Some("RecipeCodeOnCreate.minorCondition") => (false, false, false, true, false, None),
        Some("RecipeCodeOnCreate.makeMilkFromPowder")
            if inputs.first().is_some_and(|input| input.fluid.is_some()) =>
        {
            (true, false, false, false, false, None)
        }
        Some("RecipeCodeOnCreate.makeMilkFromPowder") => {
            return Err(Rejection::Constraint("makeMilkFromPowder needs a first input with a fluid row"))
        }
        Some(value) => {
            return Err(Rejection::UnsupportedCallback { attribute: "OnCreate", value: value.to_owned() })
        }
    };
    if purify_water && (inputs.iter().filter(|input| input.mode == Mode::Keep).count() != 1
        || !inputs.iter().any(|input| input.mode == Mode::Keep && input.count == 1
            && input.item_is_fluid && input.fluid.is_none() && input.alternatives == ["*"]))
    {
        return Err(Rejection::Constraint("purifyWater needs exactly one kept wildcard fluid container"));
    }
    if fixing_factor.is_some() {
        let mut damaged = inputs.iter().filter(|input| input.require_damaged);
        if !damaged.next().is_some_and(|input| {
            input.mode == Mode::Keep && input.count == 1 && input.fluid.is_none()
        }) || damaged.next().is_some() {
            return Err(Rejection::Constraint("fixing needs exactly one kept IsDamaged input"));
        }
    }
    let sharpen_grindstone = create == Some("RecipeCodeOnCreate.sharpenBladeGrindstone");
    if sharpen_grindstone {
        // The authored bench tag is the only tool: one kept IsSharpenable row, nothing else.
        let [blade] = inputs.as_slice() else {
            return Err(Rejection::Constraint("sharpenBladeGrindstone needs exactly one input row"));
        };
        if blade.mode != Mode::Keep
            || blade.count != 1
            || blade.fluid.is_some()
            || !blade.require_sharpenable
            || !blade.tags
            || metadata.tags != ["Grindstone"]
        {
            return Err(Rejection::Constraint(
                "sharpenBladeGrindstone needs one kept IsSharpenable tag row and the Grindstone bench tag",
            ));
        }
    }
    let sharpen_blade = sharpen_grindstone || create == Some("RecipeCodeOnCreate.sharpenBlade");
    if sharpen_blade && !sharpen_grindstone {
        let single_kept = |input: &&Input| {
            input.mode == Mode::Keep && input.count == 1 && input.fluid.is_none()
        };
        let tool_row = |input: &&Input| {
            single_kept(input)
                && input.tags
                && input.alternatives.iter().any(|tag| matches!(tag.as_str(), "base:whetstone" | "base:file"))
        };
        let blade_row = |input: &&Input| {
            single_kept(input) && (input.require_sharpenable || input.require_damaged)
        };
        if !inputs.iter().all(|input| input.mode == Mode::Keep)
            || !inputs.iter().any(|input| tool_row(&input))
            || !inputs.iter().any(|input| !tool_row(&input) && blade_row(&input))
        {
            return Err(Rejection::Constraint(
                "sharpenBlade needs only kept inputs: a whetstone or file tag row and an IsSharpenable or IsDamaged row",
            ));
        }
    }
    let rip_clothing = create == Some("RecipeCodeOnCreate.ripClothing");
    if rip_clothing {
        // The callback reads the first consumed garment; the placeholder outputs must be dropped
        // by `RemoveResultItems`, and every other row may only be a kept tool.
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let garment_ok = consumed.next().is_some_and(|input| {
            input.count == 1 && input.tags && input.fluid.is_none() && input.require_not_worn
                && input.allow_broken && !input.is_scaled()
        }) && consumed.next().is_none();
        if !garment_ok
            || !metadata.tags.iter().any(|tag| tag == "RemoveResultItems")
            || inputs.iter().any(|input| input.mode == Mode::Keep && (input.count != 1 || input.fluid.is_some()))
        {
            return Err(Rejection::Constraint(
                "ripClothing needs one consumed worn-excluded tag row, RemoveResultItems and only single kept tools",
            ));
        }
    }
    if create == Some("RecipeCodeOnCreate.dismantleSpear") {
        // The callback reads the one consumed spear and edits the created items by type.
        let spear_ok = matches!(inputs.as_slice(), [spear]
            if spear.mode != Mode::Keep && spear.count == 1 && spear.fluid.is_none()
                && !spear.is_scaled() && spear.inherit_head_condition);
        if !spear_ok {
            return Err(Rejection::Constraint("dismantleSpear needs one consumed InheritHeadCondition spear row"));
        }
    }
    let pick_aramid_thread = create == Some("RecipeCodeOnCreate.pickAramidThread");
    if pick_aramid_thread {
        // The callback reads the first consumed Clothing and sets the first created item's uses.
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let garment_ok = consumed.next().is_some_and(|input| {
            input.count == 1 && input.tags && input.fluid.is_none() && input.require_not_worn
                && input.allow_broken && !input.is_scaled()
        }) && consumed.next().is_none();
        if !garment_ok
            || metadata.tags.iter().any(|tag| tag == "RemoveResultItems")
            || inputs.iter().any(|input| input.mode == Mode::Keep && (input.count != 1 || input.fluid.is_some()))
        {
            return Err(Rejection::Constraint(
                "pickAramidThread needs one consumed worn-excluded tag row, kept single tools and no RemoveResultItems",
            ));
        }
    }
    if smelt_uses.is_some() {
        // The callback reads the first consumed DrainableComboItem and edits the first created
        // item: the authored shape is a leading consumed NotFull crucible row and one mapper output.
        let crucible_ok = inputs.first().is_some_and(|input| {
            input.count == 1 && !input.tags && input.mode == Mode::Destroy && input.require_not_full
                && input.item_count && input.fluid.is_none() && !input.is_scaled()
                && input.mappers == ["SmeltMapper"]
        });
        let outputs_ok = block(nodes, "outputs", "").is_some_and(|rows| {
            matches!(rows.iter().filter_map(item_row).collect::<Vec<_>>().as_slice(),
                [(1, "mapper:SmeltMapper")])
        });
        if !crucible_ok || !outputs_ok {
            return Err(Rejection::Constraint("smelting needs a leading NotFull crucible row and one mapper output"));
        }
    }
    let food_name = match create {
        Some("RecipeCodeOnCreate.inheritFoodDisplayName") => Some(FoodName::Slice),
        Some("RecipeCodeOnCreate.name_muffins") => Some(FoodName::Muffins),
        Some("RecipeCodeOnCreate.inheritFoodNameBowl") => Some(FoodName::Bowl),
        _ => None,
    };
    let food_cut = match create {
        Some("RecipeCodeOnCreate.cutChicken") => Some(FoodCut::Poultry),
        Some("RecipeCodeOnCreate.cutSmallAnimal") => Some(FoodCut::SmallAnimal),
        _ => None,
    };
    if food_cut.is_some() {
        // Stock reads the first consumed Food; only a single plain consumed row is modelled.
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let ok = matches!((consumed.next(), consumed.next()),
            (Some(input), None) if input.count == 1 && input.fluid.is_none() && !input.is_scaled());
        if !ok {
            return Err(Rejection::Constraint("food cutting needs exactly one single consumed row"));
        }
    }
    let food_prep = match create {
        Some("RecipeCodeOnCreate.makeOmelette") => Some(FoodPrep::Omelette),
        Some("RecipeCodeOnCreate.openMacAndCheese") => Some(FoodPrep::MacAndCheese),
        _ => None,
    };
    if food_prep == Some(FoodPrep::Omelette) {
        // Stock sums the consumed egg-tag foods; only plain tag rows are modelled.
        if !inputs.iter().any(|input| input.mode != Mode::Keep && input.tags && input.count > 0
            && input.alternatives.iter().any(|tag| tag == "base:egg") && input.fluid.is_none())
        {
            return Err(Rejection::Constraint("makeOmelette needs a consumed base:egg tag row"));
        }
    }
    let jarring = match create {
        Some("RecipeCodeOnCreate.makeJar") => Some(Jarring::Make),
        Some("RecipeCodeOnCreate.applyLidCondition") => Some(Jarring::Open),
        Some("RecipeCodeOnCreate.placeItemTypeInBox") => Some(Jarring::Pack),
        Some("RecipeCodeOnCreate.unpackItemTypeFromBox") => Some(Jarring::Unpack),
        _ => None,
    };
    if let Some(kind) = jarring {
        // Each callback reads fixed rows of its stock recipe, so only that exact shape is admitted.
        let fixed = |input: &Input, tags: bool, names: &[&str], count: usize| {
            input.tags == tags && input.alternatives == names && input.count == count
                && input.fluid.is_none() && !input.is_scaled()
        };
        let keeps_favorite = |input: &Input| input.allow_favorite && input.inherit_favorite;
        let shape = match (kind, inputs.as_slice()) {
            (Jarring::Make, [tool, jar, lid, produce, vinegar, salt, vessel]) => {
                tool.mode == Mode::Keep && tool.tags && tool.wear_multiplier.is_some()
                    && fixed(jar, true, &["base:jar"], 1) && jar.mode == Mode::Destroy && jar.item_count
                    && fixed(lid, false, &["Base.JarLid"], 1) && lid.mode == Mode::Use && !lid.item_count
                    && !produce.is_exclusive && produce.is_scaled() && !produce.tags
                    && produce.mode == Mode::Destroy && produce.item_count && produce.inherit_food
                    && produce.mappers == ["veggieType"] && produce.row_amount() == 1
                    && fixed(vinegar, true, &["base:vinegar"], 2) && vinegar.mode == Mode::Use
                    && fixed(salt, false, &["Base.Salt", "Base.SeasoningSalt"], 1) && salt.mode == Mode::Use
                    && vessel.alternatives == ["*"] && vessel.fluid.is_some() && vessel.count == 1
            }
            (Jarring::Open, [jar]) => {
                fixed(jar, true, &["base:preservedfood"], 1) && jar.mode == Mode::Use && jar.item_count
                    && jar.inherit_food && jar.allow_rotten && jar.mappers == ["foodType"]
            }
            (Jarring::Pack, [jars, lids]) => {
                fixed(jars, true, &["base:jar"], 6) && jars.mode == Mode::Use && jars.item_count
                    && keeps_favorite(jars)
                    && fixed(lids, false, &["Base.JarLid"], 6) && lids.mode == Mode::Use
                    // The stock script controls IsUndamaged (removed in 42.23).
                    && keeps_favorite(lids)
            }
            (Jarring::Unpack, [boxed]) => {
                fixed(boxed, false, &["Base.BoxOfJars"], 1) && boxed.mode == Mode::Use && keeps_favorite(boxed)
            }
            _ => false,
        };
        let output_ok = block(nodes, "outputs", "").is_some_and(|rows| {
            let rows: Vec<_> = rows.iter().filter_map(item_row).collect();
            match kind {
                Jarring::Make => matches!(rows.as_slice(), [(1, "mapper:veggieType")]),
                Jarring::Open => matches!(rows.as_slice(), [(1, "mapper:foodType")]),
                Jarring::Pack => matches!(rows.as_slice(), [(1, "Base.BoxOfJars")]),
                Jarring::Unpack => matches!(rows.as_slice(), [(6, "Base.EmptyJar"), (6, "Base.JarLid")]),
            }
        });
        if !shape || !output_ok || attribute(nodes, "OnTest").is_some() {
            return Err(Rejection::Constraint("jar callback needs its stock input and output rows"));
        }
    }
    let scrap_jewellery = create == Some("RecipeCodeOnCreate.scrapJewellery");
    if scrap_jewellery && !inputs.iter().any(|input| input.mode != Mode::Keep && input.fluid.is_none()) {
        return Err(Rejection::Constraint("scrapJewellery needs a consumed input"));
    }
    let replace_saw_blade = create == Some("RecipeCodeOnCreate.replaceSawBlade");
    if replace_saw_blade {
        // Stock reads consumed item 0 (the old saw) and consumed item 1 (the replacement blade).
        let single = |input: &Input| input.count == 1 && input.fluid.is_none() && !input.is_scaled();
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let ok = match (consumed.next(), consumed.next(), consumed.next()) {
            (Some(saw), Some(blade), None) => single(saw) && single(blade) && saw.allow_broken,
            _ => false,
        };
        if !ok || inputs.iter().any(|input| input.mode == Mode::Keep) {
            return Err(Rejection::Constraint(
                "replaceSawBlade needs exactly two single consumed rows: the saw and the blade",
            ));
        }
    }
    if copy_key {
        let mut keys = inputs.iter().filter(|input| {
            input.mode == Mode::Keep
                && input.count == 1
                && input.fluid.is_none()
                && input.tags
                && input.alternatives.iter().any(|tag| tag == "base:buildingkey")
        });
        if keys.next().is_none() || keys.next().is_some() {
            return Err(Rejection::Constraint("copyKey needs exactly one kept base:buildingkey tag input"));
        }
    }
    if battery_salvage.is_some()
        && !inputs.iter().any(|input| input.mode != Mode::Keep && input.fluid.is_none())
    {
        return Err(Rejection::Constraint("battery salvage needs a consumed input"));
    }
    if battery_insert {
        let mut kept = inputs.iter().filter(|input| input.mode == Mode::Keep);
        let mut used = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let target_ok = kept.next().is_some_and(|input| input.count == 1 && input.fluid.is_none())
            && kept.next().is_none();
        let battery_ok = used.next().is_some_and(|input| {
            input.count == 1 && !input.tags && input.fluid.is_none()
                && input.alternatives == ["Base.Battery"]
        }) && used.next().is_none();
        if !target_ok || !battery_ok {
            return Err(Rejection::Constraint(
                "torchBatteryInsert needs one kept target and one consumed Base.Battery",
            ));
        }
    }
    // Both callbacks read getAllConsumedItems().getFirst() as the old device,
    // so exactly one consumed (destroyed) NotFull item row must lead them.
    if let Some(kind) = refill {
        let mut used = inputs.iter().filter(|input| input.mode != Mode::Keep && input.fluid.is_none());
        let source_ok = used.next().is_some_and(|input| {
            input.count == 1 && !input.tags && input.mode == Mode::Destroy && input.require_not_full
                && input.item_count && !input.is_scaled()
        }) && used.next().is_none();
        let fuel_ok = match kind {
            Refill::Lantern => inputs.len() == 2
                && inputs[1].count == 1
                && inputs[1].alternatives == ["*"]
                && inputs[1].fluid.as_ref().is_some_and(|fluid| {
                    fluid.mode == FluidMatchMode::Exact && fluid.allowed == ["Petrol"]
                        && fluid.categories.is_empty() && (fluid.amount - 0.1).abs() < 1e-6
                }),
            Refill::BlowTorch => inputs.len() == 2
                && inputs[1].count == 1
                && !inputs[1].tags
                && inputs[1].mode == Mode::Keep
                && inputs[1].fluid.is_none()
                && inputs[1].alternatives == ["Base.PropaneTank"]
                && inputs[1].require_not_empty
                && !inputs[1].is_scaled(),
        };
        if !source_ok || !fuel_ok || inputs[0].fluid.is_some() {
            return Err(Rejection::Constraint("refill needs its stock source and fuel rows"));
        }
    }
    // Both lighter callbacks edit getAllKeepInputItems().getFirst() and create nothing.
    if let Some(kind) = lighter_refill {
        let lighter_ok = inputs.first().is_some_and(|input| {
            input.count == 1 && input.tags && input.mode == Mode::Keep && input.fluid.is_none()
                && input.alternatives == ["base:refillablelighter"] && input.require_not_full
                && input.item_count && !input.is_scaled()
        });
        let rest_ok = match kind {
            // The fluid item is the first consumed item; OnCreate runs before its one
            // use is spent, so the callback reads the pre-use charge.
            LighterRefill::Fluid => inputs.len() == 2
                && inputs[1].count == 1
                && inputs[1].tags
                && inputs[1].mode == Mode::Use
                && !inputs[1].item_count
                && inputs[1].fluid.is_none()
                && inputs[1].alternatives == ["base:lighterfluid"]
                && inputs[1].require_not_empty
                && !inputs[1].is_scaled(),
            LighterRefill::Gasoline => inputs.len() == 3
                && inputs[1].count == 1
                && inputs[1].tags
                && inputs[1].mode == Mode::Keep
                && inputs[1].fluid.is_none()
                && inputs[1].alternatives == ["base:funnel"]
                && inputs[2].count == 1
                && inputs[2].alternatives == ["*"]
                && inputs[2].fluid.as_ref().is_some_and(|fluid| {
                    fluid.mode == FluidMatchMode::Exact && fluid.allowed == ["Petrol"]
                        && fluid.categories.is_empty() && (fluid.amount - 0.01).abs() < 1e-6
                }),
        };
        if !lighter_ok || !rest_ok {
            return Err(Rejection::Constraint("lighter refill needs its stock input rows"));
        }
    }
    // Both callbacks edit the first kept garment; attaching also reads the one consumed tank.
    if let Some(kind) = oxygen_tank {
        let garment_ok = inputs.first().is_some_and(|input| {
            input.count == 1 && input.tags && input.mode == Mode::Keep && input.fluid.is_none()
                && input.alternatives == ["base:hazmatsuit", "base:scba"]
                && input.require_not_worn && input.allow_favorite && input.inherit_favorite
                && input.item_count && !input.is_scaled()
                && input.copy_clothing == (kind == OxygenTank::Add)
        });
        let rest_ok = match kind {
            OxygenTank::Remove => inputs.len() == 1,
            OxygenTank::Add => inputs.len() == 2
                && inputs[1].count == 1
                && !inputs[1].tags
                && inputs[1].mode == Mode::Destroy
                && inputs[1].fluid.is_none()
                && inputs[1].alternatives == ["Base.Oxygen_Tank"]
                && inputs[1].require_not_empty
                && inputs[1].item_count
                && !inputs[1].is_scaled(),
        };
        if !garment_ok || !rest_ok {
            return Err(Rejection::Constraint("oxygen tank recipe needs its stock input rows"));
        }
    }
    // Both callbacks edit the first kept mask; attaching also reads the one destroyed filter.
    if let Some(kind) = gas_filter {
        let mask = inputs.first().filter(|input| {
            input.count == 1 && input.tags && input.mode == Mode::Keep && input.fluid.is_none()
                && input.allow_favorite && input.item_count && !input.is_scaled()
                && !input.require_not_worn && !input.inherit_favorite && !input.copy_clothing
                && input.alternatives.len() == 1
        });
        let tag = mask.map(|input| input.alternatives[0].as_str());
        let filter_ok = |filter: &Input, tags: bool, item: &str, not_empty: bool| {
            filter.count == 1 && filter.tags == tags && filter.mode == Mode::Destroy
                && filter.fluid.is_none() && filter.alternatives == [item]
                && filter.require_not_empty == not_empty && filter.item_count && !filter.is_scaled()
        };
        let rest_ok = match (kind, tag) {
            (GasFilter::Remove, Some("base:gasmask" | "base:improvisedgasmask" | "base:respirator")) => {
                inputs.len() == 1
            }
            (GasFilter::Add, Some("base:gasmask")) => {
                inputs.len() == 2 && filter_ok(&inputs[1], true, "base:gasmaskfilter", true)
            }
            (GasFilter::Add, Some("base:respirator")) => {
                inputs.len() == 2 && filter_ok(&inputs[1], true, "base:respiratorfilter", true)
            }
            (GasFilter::Add, Some("base:improvisedgasmask")) => {
                inputs.len() == 2 && filter_ok(&inputs[1], false, "Base.RippedSheets", false)
            }
            _ => false,
        };
        if !rest_ok {
            return Err(Rejection::Constraint("gas filter recipe needs its stock input rows"));
        }
    }
    // InheritEquipped follows one consumed item: a lone plain row of one, nothing else to pick from.
    if inputs.iter().any(|input| input.inherit_equipped) {
        let ok = matches!(inputs.as_slice(), [row] if row.inherit_equipped && row.count == 1
            && !row.tags && row.mode == Mode::Use && row.fluid.is_none() && !row.is_scaled());
        if !ok {
            return Err(Rejection::Constraint("InheritEquipped needs one plain consumed item row"));
        }
    }
    // Unseal edits one retained, counted, sealed fluid container: no fluid row, scaling or
    // mixed-in callbacks, so the item, its mixture and its condition are the only state touched.
    let unseal = inputs.iter().any(|input| input.unseal);
    if unseal {
        let mut rows = inputs.iter().filter(|input| input.unseal);
        let ok = rows.next().is_some_and(|input| {
            input.count == 1 && input.mode == Mode::Keep && input.item_count && input.require_sealed
                && input.fluid.is_none() && !input.item_is_fluid && !input.is_scaled()
                && input.mappers.is_empty() && input.wear_multiplier.is_none()
                && !input.inherit_favorite
        }) && rows.next().is_none();
        if !ok || attribute(nodes, "OnCreate").is_some() || attribute(nodes, "OnTest").is_some() {
            return Err(Rejection::Constraint("Unseal needs one retained, counted, IsSealed row"));
        }
    }
    // assignRagFilterLife reads the first destroyed rag and edits the one created mask.
    if rag_filter_life {
        let mut rags = inputs.iter().filter(|input| input.alternatives.iter().any(|name| name == "Base.RippedSheets"));
        let rag_ok = rags.next().is_some_and(|input| {
            input.count == 1 && !input.tags && input.mode == Mode::Destroy && input.fluid.is_none()
                && input.alternatives == ["Base.RippedSheets"] && !input.is_scaled()
        }) && rags.next().is_none();
        if !rag_ok {
            return Err(Rejection::Constraint("assignRagFilterLife needs one destroyed Base.RippedSheets"));
        }
    }
    if dismantle_electronics {
        // The callback reads getAllConsumedItems().getFirst() and expects one device.
        let mut used = inputs.iter().filter(|input| input.mode != Mode::Keep);
        if !used.next().is_some_and(|input| input.count == 1 && input.fluid.is_none() && !input.tags)
            || used.next().is_some()
        {
            return Err(Rejection::Constraint("dismantleElectronics needs one consumed device"));
        }
    }
    // Both callbacks read one consumed row and one mapped output row; no other normal
    // input or output behaviour changes, so anything else is not the stock shape.
    if let Some(kind) = packing {
        let row_ok = match inputs.as_slice() {
            [row] => {
                !row.tags && row.mode == Mode::Use && row.fluid.is_none() && !row.mappers.is_empty()
                    && row.allow_favorite && row.inherit_favorite
                    && (kind == Packing::Unpack || (row.item_count && row.is_exclusive))
                    && (kind == Packing::Place || (row.count == 1 && !row.is_scaled()))
            }
            _ => false,
        };
        let output_ok = block(nodes, "outputs", "").is_some_and(|rows| {
            matches!(rows, [row] if item_row(row).is_some_and(|(count, item)| {
                item.starts_with("mapper:") && !item.contains(char::is_whitespace)
                    && (kind == Packing::Unpack || count == 1)
            }))
        });
        if !row_ok || !output_ok {
            return Err(Rejection::Constraint("box packing needs its stock input and output rows"));
        }
    }
    let mut mappers = HashMap::new();
    for node in nodes {
        if let Node::Block(kind, name, entries) = node {
            if kind.eq_ignore_ascii_case("itemMapper")
                && mappers
                    .insert(name.clone(), item_mapper(module, entries)?)
                    .is_some()
            {
                return Err(Rejection::Constraint("duplicate itemMapper name"));
            }
        }
    }
    if inputs
        .iter()
        .flat_map(|input| &input.mappers)
        .any(|name| !mappers.contains_key(name))
    {
        return Err(Rejection::Constraint("input references undefined itemMapper"));
    }
    // The oxygen tank callbacks create nothing from rows, so stock scripts may omit the block.
    let outputs = block(nodes, "outputs", "")
        .or_else(|| oxygen_tank.map(|_| &[][..]))
        .or_else(|| gas_filter.map(|_| &[][..]))
        .or_else(|| unseal.then_some(&[][..]))
        // FixSaw omits the block; sharpenBlade creates nothing from rows.
        .or_else(|| sharpen_blade.then_some(&[][..]))
        // scrapJewellery's gem-only recipe authors no outputs block; the callback creates the gems.
        .or_else(|| scrap_jewellery.then_some(&[][..]))
        .ok_or(Rejection::Missing("outputs block"))?
        .iter()
        .map(|node| {
            let bad = || malformed("output row", node);
            let (count, item) = item_row(node).ok_or_else(bad)?;
            let mut lit = false;
            let (item, keep, no_uses, blunt, one_use) = match item.split_once(char::is_whitespace) {
                Some((name, flags)) if flags.trim() == "flags[DontInheritCondition]" => {
                    (name, true, false, false, false)
                }
                Some((name, flags)) if flags.trim() == "flags[HasNoUses]" => {
                    (name, false, true, false, false)
                }
                Some((name, flags)) if flags.trim() == "flags[IsBlunt]" => {
                    (name, false, false, true, false)
                }
                Some((name, flags)) if flags.trim() == "flags[HasOneUse]" => {
                    (name, false, false, false, true)
                }
                Some((name, flags)) if flags.trim() == "flags[EquipSecondary;SetActivated]" => {
                    lit = true;
                    (name, false, false, false, false)
                }
                Some(_) => return Err(bad()),
                None => (item, false, false, false, false),
            };
            let kind = if let Some(name) = item.strip_prefix("mapper:") {
                if !mappers.contains_key(name) {
                    return Err(Rejection::Constraint("output references undefined itemMapper"));
                }
                OutputKind::Mapper(name.to_owned())
            } else {
                OutputKind::Item(qualified(module, item).ok_or_else(bad)?)
            };
            Ok(Output {
                kind,
                count,
                keep_condition: keep,
                no_uses,
                blunt,
                one_use,
                lit,
            })
        })
        .collect::<Result<Vec<_>, Rejection>>()?;
    if copy_key && (outputs.len() != 1 || outputs[0].count != 1) {
        return Err(Rejection::Constraint("copyKey needs exactly one single-count output"));
    }
    if inputs.is_empty() {
        return Err(Rejection::Constraint("no inputs"));
    }
    let cut_fish = create == Some("RecipeCodeOnCreate.cutFish");
    if cut_fish != (attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.cutFish")) {
        return Err(Rejection::Constraint("cutFish OnCreate and OnTest must be paired"));
    }
    if cut_fish {
        // Stock reads the first consumed Food and creates the authored fillet pair.
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let ok = matches!((consumed.next(), consumed.next()),
            (Some(input), None) if input.count == 1 && input.fluid.is_none() && !input.is_scaled()
                && input.tags && input.alternatives == ["base:uncutfish"] && input.inherit_food_age)
            && matches!(outputs.as_slice(), [output] if output.count == 2
                && matches!(&output.kind, OutputKind::Item(item) if item == "Base.FishFillet"));
        if !ok {
            return Err(Rejection::Constraint("cutFish needs one consumed uncutfish row and two fillet outputs"));
        }
    }
    let slice_head = create == Some("RecipeCodeOnCreate.sliceAnimalHead");
    if slice_head {
        // Stock reads the first consumed head; the skull comes from the ordinary mapped output.
        let mut consumed = inputs.iter().filter(|input| input.mode != Mode::Keep);
        let ok = matches!((consumed.next(), consumed.next()),
            (Some(input), None) if input.count == 1 && input.fluid.is_none() && !input.is_scaled()
                && input.tags && input.alternatives == ["base:animalhead"] && input.allow_rotten
                && input.mappers == ["HeadSkullMapper"])
            && matches!(outputs.as_slice(), [output] if output.count == 1
                && matches!(&output.kind, OutputKind::Mapper(name) if name == "HeadSkullMapper"));
        if !ok {
            return Err(Rejection::Constraint("sliceAnimalHead needs one consumed head row and the skull mapper output"));
        }
    }
    let table_game = match create {
        Some("RecipeCodeOnCreate.drawRandomCard") => Some(TableGame::Card),
        Some("RecipeCodeOnCreate.rollDice") => Some(TableGame::Dice),
        _ => None,
    };
    let scratch_ticket = create == Some("RecipeCodeOnCreate.scratchTicket");
    if scratch_ticket
        && (attribute(nodes, "OnTest") != Some("RecipeCodeOnTest.scratchTicket")
            || !matches!(inputs.as_slice(), [item] if item.count == 1
                && item.mode == Mode::Use && item.fluid.is_none() && !item.is_scaled()
                && item.alternatives == ["Base.ScratchTicket"])
            || !matches!(outputs.as_slice(), [item] if item.count == 1
                && matches!(&item.kind, OutputKind::Item(name) if name == "Base.ScratchTicket")))
    {
        return Err(Rejection::Constraint("scratchTicket needs an unscratched ticket and one ticket output"));
    }
    let dye_clothes = create == Some("RecipeCodeOnCreate.inheritColorFromMaterial");
    let mut coloring = inputs.iter().filter_map(|input| input.fluid.as_ref())
        .filter(|fluid| fluid.inherit_color);
    if dye_clothes {
        let valid_dye = matches!((coloring.next(), coloring.next()), (Some(fluid), None)
            if fluid.allowed == ["Dye"] && fluid.mode == FluidMatchMode::Exact
                && !fluid.any_fluid && fluid.categories.is_empty());
        let mut garments = inputs.iter().filter(|input| input.require_not_worn);
        let valid_garment = matches!((garments.next(), garments.next()), (Some(input), None)
            if input.fluid.is_none() && input.mode == Mode::Keep && input.count == 1
                && !input.is_scaled() && input.tags && input.alternatives == ["base:canbedyed"]);
        if !valid_dye || !valid_garment || inputs.iter().any(|input| input.inherit_color) {
            return Err(Rejection::Constraint("clothes dyeing needs a dye sample and one kept unworn garment"));
        }
    } else if coloring.next().is_some() {
        return Err(Rejection::Constraint("fluid color inheritance needs a supported callback"));
    }
    if table_game.is_some()
        && !matches!(inputs.as_slice(), [item] if item.count == 1
            && item.mode == Mode::Keep && item.fluid.is_none() && !item.is_scaled())
    {
        return Err(Rejection::Constraint("card and dice recipes need one kept item"));
    }
    // An unsealing recipe may produce no item (beer) or one stock item (wine cork).
    if !unseal && outputs.is_empty() != (make_milk_from_powder || fixing_factor.is_some() || sharpen_blade || purify_water || open_water_can || unlabeled_can.is_some() || battery_insert || lighter_refill.is_some() || oxygen_tank.is_some() || gas_filter.is_some() || add_to_pack || table_game.is_some() || dye_clothes || (scrap_jewellery && outputs.is_empty())) {
        return Err(Rejection::Constraint("output presence does not match callback"));
    }
    if rag_filter_life
        && !matches!(outputs.as_slice(), [output] if output.count == 1
            && matches!(&output.kind, OutputKind::Item(name) if name == "Base.Hat_ImprovisedGasMask"))
    {
        return Err(Rejection::Constraint("assignRagFilterLife needs the one improvised gas mask output"));
    }
    if radio_craft && (outputs.len() != 1 || outputs[0].count != 1 || !matches!(outputs[0].kind, OutputKind::Item(_))) {
        return Err(Rejection::Constraint("radioCraft needs exactly one fixed output"));
    }
    if make_coffee && (outputs.len() != 1 || outputs[0].count != 1) {
        return Err(Rejection::Constraint("makeCoffee needs exactly one single-count output"));
    }
    if inputs.iter().map(|input| input.count).sum::<usize>() > 512
        || outputs.iter().map(|output| output.count).sum::<usize>() > 512
    {
        return Err(Rejection::Constraint("total input or output count exceeds 512"));
    }
    if log_stack == Some(LogStack::Create)
        && (outputs.len() != 1 || outputs[0].count != 1
            || !matches!(&outputs[0].kind, OutputKind::Item(name) if log_stack_rope_count(name).is_some()))
    {
        return Err(Rejection::Constraint("createLogStack needs one known log stack output"));
    }
    if log_stack == Some(LogStack::Split)
        && !(inputs.len() == 1 && inputs[0].count == 1 && !inputs[0].tags
            && inputs[0].mode == Mode::Use && inputs[0].alternatives.len() == 1
            && log_stack_rope_count(&inputs[0].alternatives[0]).is_some())
    {
        return Err(Rejection::Constraint("splitLogStack needs one known log stack input"));
    }
    // Native InheritWeight only changes transient raw weight fields. The
    // installed split fillets derive actual and carry weight from split hunger
    // and are saved without custom weight, so no persistent override is needed.
    if inputs.iter().any(|input| input.inherit_weight)
        && !(cut_fillet
            && inputs.iter().filter(|input| input.inherit_weight).all(|input| {
                input.inherit_food && input.alternatives.as_slice() == ["Base.FishFillet"]
            })
            && outputs.len() == 1
            && outputs[0].count == 2
            && matches!(&outputs[0].kind, OutputKind::Item(item) if item == "Base.FishFillet"))
    {
        return Err(Rejection::Constraint("InheritWeight only supported for fish fillet cutting"));
    }
    // Animal-feed tufts are food stacks counted in hunger uses; that accounting
    // (and their craft-name coverage) is not part of the supported families.
    let smithing = attribute(nodes, "category") == Some("Blacksmithing")
        || metadata
            .skills
            .iter()
            .any(|(skill, _)| skill == "Blacksmith")
        || xp.iter().any(|(skill, _)| skill == "Blacksmith");
    Ok(Recipe {
        time: metadata.time,
        tags: metadata.tags.clone(),
        skills: metadata.skills.clone(),
        need_to_learn: metadata.need_to_learn,
        meta_recipe: metadata.meta_recipe.clone(),
        auto_learn_any: metadata.auto_learn_any.clone(),
        auto_learn_all: metadata.auto_learn_all.clone(),
        xp,
        inputs,
        outputs,
        mappers,
        smithing,
        make_milk_from_powder,
        open_and_eat,
        make_coffee,
        minor_condition,
        make_sushi,
        fixing_factor,
        sharpen_blade,
        sharpen_grindstone,
        rip_clothing,
        pick_aramid_thread,
        fix_fishing_rope: create == Some("RecipeCodeOnCreate.fixFishingRope"),
        dismantle_fishing_net: create == Some("RecipeCodeOnCreate.dismantleFishingNet"),
        knapp_flake: create == Some("RecipeCodeOnCreate.knappFlake"),
        table_game,
        scratch_ticket,
        dye_clothes,
        carve_spear: create == Some("RecipeCodeOnCreate.carveSpear"),
        transfer_weapon_parts: create == Some("RecipeCodeOnCreate.shotgunSawnoff"),
        slightly_more_durable: create == Some("RecipeCodeOnCreate.slightlyMoreDurable"),
        dismantle_spear: create == Some("RecipeCodeOnCreate.dismantleSpear"),
        fire_harden_spear: create == Some("RecipeCodeOnCreate.fireHardenSpear"),
        untie_headband: create == Some("RecipeCodeOnCreate.untieHeadband"),
        sew_hide_jacket: create == Some("RecipeCodeOnCreate.sewHideJacket"),
        set_ecru_color: create == Some("RecipeCodeOnCreate.setEcruColor"),
        open_fire: attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.openFire"),
        smelt_uses,
        scrap_jewellery,
        replace_saw_blade,
        food_name,
        food_cut,
        food_prep,
        jarring,
        cut_fillet,
        cut_fish,
        slice_head,
        purify_water,
        log_stack,
        open_water_can,
        open_can_with_knife,
        unlabeled_can,
        copy_key,
        battery_salvage,
        battery_insert,
        dismantle_electronics,
        radio_craft,
        refill,
        lighter_refill,
        oxygen_tank,
        gas_filter,
        unseal,
        rag_filter_life,
        packing,
        generic_packing,
        break_glass: attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.breakGlass"),
        hot_fluid_container: attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.hotFluidContainer"),
        can_add_to_pack: attribute(nodes, "OnTest") == Some("RecipeCodeOnTest.canAddToPack"),
        add_to_pack,
    })
}

pub fn log_stack_rope_count(full_type: &str) -> Option<usize> {
    match full_type {
        "Base.FirewoodBundle" => Some(1),
        "Base.LogStacks2" | "Base.LogStacks3" | "Base.LogStacks4" => Some(2),
        _ => None,
    }
}

impl Catalog {
    /// Stock registers every possible mapped output, including the default.
    pub fn mapped_research_recipes(&self, item: &str) -> Vec<&str> {
        self.mapped_research
            .get(item)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect()
    }

    fn register_mapped_research(&mut self, module: &str, id: &str, nodes: &[Node]) {
        let Some(outputs) = block(nodes, "outputs", "") else {
            return;
        };
        for (_, item) in outputs.iter().filter_map(item_row) {
            let Some(mapper) = item
                .split_whitespace()
                .next()
                .and_then(|item| item.strip_prefix("mapper:"))
            else {
                continue;
            };
            let Some(mapper) =
                block(nodes, "itemMapper", mapper).and_then(|entries| item_mapper(module, entries).ok())
            else {
                continue;
            };
            for result in mapper
                .default
                .into_iter()
                .chain(mapper.patterns.into_iter().map(|(result, _)| result))
            {
                let recipes = self.mapped_research.entry(result).or_default();
                if !recipes.iter().any(|recipe| recipe == id) {
                    recipes.push(id.to_owned());
                }
            }
        }
    }

    pub fn load(media: &Path) -> Self {
        Self::load_inner(media, None)
    }

    /// Loads the same catalog and also reports why each recipe was rejected.
    pub fn load_with_diagnostics(media: &Path) -> (Self, Vec<RecipeDiagnostic>) {
        let mut result = Self::load_inner(media, Some(Vec::new()));
        let diagnostics = result.diagnostics.take().unwrap_or_default();
        (result, diagnostics)
    }

    fn load_inner(media: &Path, diagnostics: Option<Vec<RecipeDiagnostic>>) -> Self {
        let mut result = Self { diagnostics, ..Self::default() };
        if let Ok(text) = fs::read_to_string(media.join("scripts/generated/evolvedrecipes.txt")) {
            result.read_script(&text);
        }
        for path in ["scripts/generated/recipes", "scripts/generated/entities"] {
            result.read_dir(&media.join(path));
        }
        result
    }

    fn diagnose(&mut self, id: String, reason: impl FnOnce() -> Rejection) {
        if let Some(list) = &mut self.diagnostics {
            list.push(RecipeDiagnostic { id, reason: reason() });
        }
    }

    fn read_dir(&mut self, path: &Path) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort_unstable();
        for path in paths {
            if path.is_dir() {
                self.read_dir(&path);
            } else if path.extension().is_some_and(|ext| ext == "txt") {
                if let Ok(text) = fs::read_to_string(path) {
                    self.read_script(&text);
                }
            }
        }
    }

    fn read_script(&mut self, text: &str) {
        let text = strip_comments(&text.replace("\r\n", "\n"));
        let versions = drying_script_versions(&text);
        for module in parse_nodes(&text) {
            let Node::Block(kind, module, nodes) = module else {
                continue;
            };
            if kind != "module" {
                continue;
            }
            for node in nodes {
                let Node::Block(kind, name, nodes) = node else {
                    continue;
                };
                if kind.eq_ignore_ascii_case("craftRecipe") {
                    if let Some(id) = qualified(&module, &name) {
                        if let Some(recipe) = versions.get(&id)
                            .and_then(|&version| drying_recipe(&module, &nodes, version))
                        {
                            self.drying_recipes.insert(id, recipe);
                        }
                    }
                    let Some(id) = qualified(&module, &name) else {
                        self.diagnose(name.clone(), || Rejection::Malformed {
                            what: "recipe name",
                            text: name.clone(),
                        });
                        continue;
                    };
                    match research_recipe(&nodes) {
                        Err(reason) => self.diagnose(id, || reason),
                        Ok(metadata) => {
                        match recipe(&module, &nodes, &metadata) {
                            Ok(recipe) => {
                                self.recipes.insert(id.clone(), recipe);
                            }
                            Err(reason) => self.diagnose(id.clone(), || reason),
                        }
                        if metadata.need_to_learn && (!metadata.auto_learn_any.is_empty() || !metadata.auto_learn_all.is_empty()) {
                            self.automatic.insert(id.clone(), metadata.clone());
                        } else {
                            self.automatic.remove(&id);
                        }
                        if metadata.can_be_researched() {
                            self.register_mapped_research(&module, &id, &nodes);
                            self.research.insert(id, metadata);
                        }
                        }
                    }
                } else if kind.eq_ignore_ascii_case("evolvedrecipe") {
                    if let Some(recipe) = parse_evolved_recipe(&module, &name, &nodes) {
                        self.evolved.insert(format!("{module}.{name}"), recipe);
                    }
                } else if kind == "entity" {
                    self.read_bench(&nodes);
                    self.read_drying_anchors(&nodes);
                }
            }
        }
    }

    fn read_drying_anchors(&mut self, nodes: &[Node]) {
        let Some(processor) = block(nodes, "component", "DryingCraftLogic") else { return };
        let Some(tag) = attribute(processor, "Recipes") else { return };
        if !matches!(tag, "DryingRackGrain" | "DryingRackHerb") && !LEATHER_TAGS.contains(&tag) {
            return;
        }
        let capacity = block(nodes, "component", "Resources")
            .and_then(|resources| block(resources, "group", "craft_inputs"))
            .and_then(|group| group.iter().find_map(|node| match node {
                Node::Line(line) => line.strip_prefix("Item@Input@")?.split('@').next()?.parse().ok(),
                _ => None,
            }));
        if let (Some(capacity), Some(anim)) = (capacity, attribute(processor, "actionAnim")) {
            self.drying_logic.insert(tag.to_owned(), DryingLogic { capacity, anim: anim.to_owned() });
        }
        let Some(sprites) = block(nodes, "component", "SpriteConfig") else { return };
        for node in sprites {
            let Node::Block(kind, _, face) = node else { continue };
            if kind != "face" {
                continue;
            }
            let Some(layer) = block(face, "layer", "") else { continue };
            // The stock entity master is the first occupied tile of the face.
            let sprite = layer.iter().filter_map(|node| match node {
                Node::Attribute(name, row) if name == "row" => Some(row.split_whitespace()),
                _ => None,
            }).flatten().find(|tile| !matches!(*tile, "true" | "false"));
            if let Some(sprite) = sprite {
                self.drying_anchors.insert(sprite.to_owned(), tag.to_owned());
            }
        }
    }

    fn read_bench(&mut self, nodes: &[Node]) {
        let Some(bench) = block(nodes, "component", "CraftBench") else {
            return;
        };
        let Some(recipes) = attribute(bench, "Recipes") else {
            return;
        };
        let Some(sprites) = block(nodes, "component", "SpriteConfig") else {
            return;
        };
        for node in sprites {
            let Node::Block(kind, _, face) = node else {
                continue;
            };
            if kind != "face" {
                continue;
            }
            let Some(layer) = block(face, "layer", "") else {
                continue;
            };
            for node in layer {
                if let Node::Attribute(key, row) = node {
                    if key == "row" {
                        for sprite in row.split_whitespace() {
                            self.benches
                                .entry(sprite.to_owned())
                                .or_default()
                                .extend(words(recipes).map(str::to_owned));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_inline_fluid_modes_accept_independent_type_and_category_filters() {
        let parse = |line: &str| fluid_input(&Node::Line(line.to_owned())).unwrap();
        let primary = parse("-fluid 0.25 [Water;TaintedWater] categories[Water;Beverage] mode:Primary");
        assert_eq!(primary.amount, 0.25);
        assert_eq!(primary.allowed, ["Water", "TaintedWater"]);
        assert_eq!(primary.categories, ["Water", "Beverage"]);
        assert_eq!(primary.mode, FluidMatchMode::Primary);
        let anything = parse("-fluid 0.25 mode:anything");
        assert_eq!(anything.mode, FluidMatchMode::Anything);
        assert!(anything.allowed.is_empty());
        let wildcard = parse("-fluid 0.25 [Water;*] categories[Medical]");
        assert!(wildcard.any_fluid);
        assert!(wildcard.allowed.is_empty() && wildcard.categories.is_empty());
        assert_eq!(wildcard.mode, FluidMatchMode::Exact);
    }

    #[test]
    fn installed_oxygen_tank_recipes_are_admitted_with_their_stock_rows() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        assert!(!rejected.iter().any(|d| d.id.contains("oxygen_tank")), "{rejected:?}");
        let put = &catalog.recipes["Base.put_oxygen_tank"];
        assert_eq!(put.oxygen_tank, Some(OxygenTank::Add));
        assert!(put.outputs.is_empty() && put.inputs.len() == 2);
        assert!(put.inputs[0].copy_clothing && put.inputs[0].require_not_worn);
        assert_eq!(put.inputs[1].mode, Mode::Destroy);
        assert!(put.inputs[1].require_not_empty);
        let remove = &catalog.recipes["Base.remove_oxygen_tank"];
        assert_eq!(remove.oxygen_tank, Some(OxygenTank::Remove));
        assert!(remove.outputs.is_empty() && remove.inputs.len() == 1);
        assert!(!remove.inputs[0].copy_clothing && remove.inputs[0].inherit_favorite);
    }

    #[test]
    fn installed_gas_filter_recipes_are_admitted_with_their_stock_rows() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let ours = ["MakeImprovisedGasMask", "PutFilterOnGasMask", "RemoveGasMaskFilter", "PutRagInImprovisedGasMask",
            "RemoveRagFromImprovisedGasMask", "PutFiltersOnRespirator", "RemoveRespiratorFilters"];
        assert!(!rejected.iter().any(|d| ours.iter().any(|name| d.id.contains(name))), "{rejected:?}");
        for (name, kind, tag) in [
            ("PutFilterOnGasMask", GasFilter::Add, "base:gasmask"),
            ("PutRagInImprovisedGasMask", GasFilter::Add, "base:improvisedgasmask"),
            ("PutFiltersOnRespirator", GasFilter::Add, "base:respirator"),
            ("RemoveGasMaskFilter", GasFilter::Remove, "base:gasmask"),
            ("RemoveRagFromImprovisedGasMask", GasFilter::Remove, "base:improvisedgasmask"),
            ("RemoveRespiratorFilters", GasFilter::Remove, "base:respirator"),
        ] {
            let recipe = &catalog.recipes[&format!("Base.{name}")];
            assert_eq!(recipe.gas_filter, Some(kind), "{name}");
            assert!(recipe.outputs.is_empty() && !recipe.rag_filter_life);
            assert_eq!(recipe.inputs[0].alternatives, [tag]);
            assert_eq!(recipe.inputs[0].mode, Mode::Keep);
            assert_eq!(recipe.inputs.len(), if kind == GasFilter::Add { 2 } else { 1 });
            assert!(!recipe.inputs[0].require_not_worn && !recipe.inputs[0].copy_clothing);
        }
        let rag = &catalog.recipes["Base.PutRagInImprovisedGasMask"];
        assert!(!rag.inputs[1].require_not_empty && rag.inputs[1].alternatives == ["Base.RippedSheets"]);
        assert!(catalog.recipes["Base.PutFilterOnGasMask"].inputs[1].require_not_empty);
        let make = &catalog.recipes["Base.MakeImprovisedGasMask"];
        assert!(make.rag_filter_life && make.gas_filter.is_none());
    }

    #[test]
    fn gas_filter_callbacks_must_be_paired_with_their_tests_and_stock_rows() {
        let load = |create: &str, test: &str, rows: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, OnCreate = RecipeCodeOnCreate.{create}, \
                 OnTest = RecipeCodeOnTest.{test}, inputs {{ {rows} }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        let mask = "item 1 tags[base:gasmask] mode:keep flags[AllowFavorite;ItemCount],";
        let filter = "item 1 tags[base:gasmaskfilter] flags[ItemCount;NotEmpty] mode:destroy,";
        assert!(load("removeGasFilter", "haveFilter", mask));
        assert!(load("addGasFilter", "noFilter", &format!("{mask} {filter}")));
        assert!(!load("removeGasFilter", "noFilter", mask));
        assert!(!load("addGasFilter", "haveFilter", &format!("{mask} {filter}")));
        assert!(!load("addGasFilter", "noFilter", mask), "attach needs its filter row");
        assert!(!load("removeGasFilter", "haveFilter", &format!("{mask} {filter}")));
        assert!(!load("addGasFilter", "noFilter", &format!("{mask} item 1 tags[base:gasmaskfilter] flags[ItemCount] mode:destroy,")));
        assert!(!load("removeGasFilter", "haveFilter",
            "item 1 tags[base:gasmask] mode:keep flags[IsNotWorn;AllowFavorite;ItemCount],"));
        assert!(!load("removeGasFilter", "haveFilter", "item 1 tags[base:scba] mode:keep flags[AllowFavorite;ItemCount],"));
    }

    #[test]
    fn installed_scrap_jewellery_recipes_are_admitted_with_authored_rows() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let names = ["scrap_jewellery", "Scrap_Gold_Jewellery", "Scrap_Silver_Jewellery"];
        assert!(!rejected.iter().any(|d| names.iter().any(|name| d.id.contains(name))), "{rejected:?}");
        for (name, outputs) in names.into_iter().zip([0, 1, 1]) {
            let recipe = &catalog.recipes[&format!("Base.{name}")];
            assert!(recipe.scrap_jewellery && recipe.outputs.len() == outputs && recipe.inputs.len() == 2, "{name}");
        }
    }

    #[test]
    fn installed_sealed_beverage_recipes_are_admitted_with_their_flags() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let ids = ["OpenBottleOfBeer", "OpenCanOfBeverage", "OpenBottleOfWine", "PackBeerBottles", "PackBoxOfWine"];
        assert!(!rejected.iter().any(|d| ids.iter().any(|name| d.id.contains(name))), "{rejected:?}");
        for name in ids {
            let recipe = &catalog.recipes[&format!("Base.{name}")];
            let sealed: Vec<_> = recipe.inputs.iter().filter(|input| input.require_sealed).collect();
            assert_eq!(sealed.len(), 1, "{name}");
            assert_eq!(recipe.unseal, sealed[0].unseal, "{name}");
            assert_eq!(sealed[0].mode == Mode::Keep, recipe.unseal, "{name}");
        }
        assert!(catalog.recipes["Base.OpenBottleOfBeer"].outputs.is_empty());
        assert!(catalog.recipes["Base.OpenCanOfBeverage"].outputs.is_empty());
        assert_eq!(catalog.recipes["Base.OpenBottleOfWine"].outputs.len(), 1);
        // No installed recipe uses IsNotSealed, so the flag stays unsupported.
        let mut unsealing: Vec<_> = catalog.recipes.iter().filter(|(_, recipe)| recipe.unseal).map(|(id, _)| id.as_str()).collect();
        unsealing.sort_unstable();
        assert_eq!(unsealing, ["Base.OpenBottleOfBeer", "Base.OpenBottleOfWine", "Base.OpenCanOfBeverage"]);
    }

    #[test]
    fn installed_fishing_callbacks_are_admitted_with_authored_metadata() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, _) = Catalog::load_with_diagnostics(&assets);
        for id in ["Base.MakeFishingRod", "Base.FixFishingRod"] {
            let recipe = &catalog.recipes[id];
            assert!(recipe.fix_fishing_rope && !recipe.dismantle_fishing_net, "{id}");
            assert_eq!(recipe.outputs.len(), 1);
            assert!(recipe.tags.iter().any(|tag| tag == "Fishing"), "{id}");
            assert!(!recipe.auto_learn_any.is_empty(), "{id}");
        }
        let net = &catalog.recipes["Base.GetWireBack"];
        assert!(net.dismantle_fishing_net && !net.fix_fishing_rope);
        assert_eq!(net.outputs.len(), 1);
        assert!(!catalog.recipes["Base.MakeFishingNet"].dismantle_fishing_net);
    }

    #[test]
    fn installed_thread_recipes_are_admitted_with_one_use_and_the_aramid_callback() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, _) = Catalog::load_with_diagnostics(&assets);
        for id in ["Base.PickThread", "Base.MakeSinewThread", "Base.GatherGunpowder"] {
            assert!(catalog.recipes[id].outputs.iter().all(|output| output.one_use), "{id}");
        }
        let aramid = &catalog.recipes["Base.PickAramidThread"];
        assert!(aramid.pick_aramid_thread && !aramid.rip_clothing);
        assert_eq!(aramid.outputs.len(), 1);
        assert!(!aramid.outputs[0].one_use);
    }

    #[test]
    fn installed_blunt_outputs_are_admitted_and_keep_mapper_rows() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, _) = Catalog::load_with_diagnostics(&assets);
        let blunt = |id: &str| catalog.recipes[id].outputs.iter().filter(|o| o.blunt).count();
        assert_eq!(catalog.recipes.values().filter(|r| r.outputs.iter().any(|o| o.blunt)).count(), 36);
        assert_eq!(blunt("Base.Forge_Crude_Blade"), 1);
        // The mapper output after the blunt row stays an ordinary, non-blunt mapper row.
        let shortsword = &catalog.recipes["Base.Forge_Crude_Shortsword_Blade"];
        assert!(shortsword.outputs[0].blunt && !shortsword.outputs[1].blunt);
        assert!(matches!(shortsword.outputs[1].kind, OutputKind::Mapper(_)));
    }

    #[test]
    fn unseal_needs_one_retained_counted_sealed_row_and_no_callbacks() {
        let load = |extra: &str, rows: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, {extra} inputs {{ {rows} }} outputs {{ }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        let ok = "item 1 [Base.BeerBottle] mode:keep flags[IsSealed;Unseal;ItemCount],";
        assert!(load("", ok));
        assert!(!load("", "item 1 [Base.BeerBottle] mode:keep flags[Unseal;ItemCount],"), "needs IsSealed");
        assert!(!load("", "item 1 [Base.BeerBottle] mode:destroy flags[IsSealed;Unseal;ItemCount],"), "needs keep");
        assert!(!load("", "item 1 [Base.BeerBottle] mode:keep flags[IsSealed;Unseal],"), "needs ItemCount");
        assert!(!load("", "item 2 [Base.BeerBottle] mode:keep flags[IsSealed;Unseal;ItemCount],"));
        assert!(!load("", &format!("{ok} {ok}")), "one unseal row only");
        assert!(!load("OnCreate = RecipeCodeOnCreate.minorCondition,", ok));
        assert!(!load("OnTest = RecipeCodeOnTest.cutFillet,", ok));
        assert!(!load("", "item 1 [Base.BeerBottle] mode:keep flags[IsNotSealed;Unseal;ItemCount],"));
    }

    #[test]
    fn installed_sharpening_recipes_are_admitted_including_the_grindstone() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        for name in ["SharpenBlade", "SharpenBladePoorlyWithFile", "FixSaw"] {
            let recipe = catalog.recipes.get(&format!("Base.{name}")).unwrap_or_else(|| {
                panic!("{name} rejected: {:?}", rejected.iter().filter(|d| d.id.contains(name)).collect::<Vec<_>>())
            });
            assert!(recipe.sharpen_blade && recipe.outputs.is_empty(), "{name}");
            assert!(recipe.inputs.iter().all(|input| input.mode == Mode::Keep), "{name}");
        }
        assert!(catalog.recipes["Base.SharpenBlade"].inputs[0].require_sharpenable);
        assert!(catalog.recipes["Base.FixSaw"].inputs[0].require_damaged);
        assert!(!catalog.recipes["Base.FixSaw"].inputs[0].require_sharpenable);
        let grindstone = catalog.recipes.get("Base.SharpenBladeWithGrindstone").unwrap_or_else(|| {
            panic!("grindstone rejected: {:?}", rejected.iter().filter(|d| d.id.contains("Grindstone")).collect::<Vec<_>>())
        });
        assert!(grindstone.sharpen_blade && grindstone.sharpen_grindstone && grindstone.outputs.is_empty());
        assert_eq!(grindstone.tags, ["Grindstone"]);
        assert!(matches!(grindstone.inputs.as_slice(), [row] if row.mode == Mode::Keep
            && row.count == 1 && row.require_sharpenable));
        assert!(catalog.recipes.iter().all(|(id, recipe)| recipe.sharpen_grindstone == (id == "Base.SharpenBladeWithGrindstone")));
    }

    #[test]
    fn grindstone_sharpening_needs_one_kept_blade_row_and_only_the_bench_tag() {
        let load = |tags: &str, rows: &str, outputs: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, {tags} OnCreate = RecipeCodeOnCreate.sharpenBladeGrindstone, \
                 inputs {{ {rows} }} outputs {{ {outputs} }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        let blade = "item 1 tags[base:sharpenable] mode:keep flags[IsSharpenable],";
        assert!(load("Tags = Grindstone,", blade, ""));
        assert!(!load("", blade, ""), "needs the bench tag");
        assert!(!load("Tags = Grindstone;InHandCraft,", blade, ""), "bench tag only");
        assert!(!load("Tags = Grindstone,", "item 1 tags[base:sharpenable] mode:keep,", ""), "needs IsSharpenable");
        assert!(!load("Tags = Grindstone,", "item 1 tags[base:sharpenable] flags[IsSharpenable],", ""), "blade must be kept");
        assert!(!load("Tags = Grindstone,", "item 2 tags[base:sharpenable] mode:keep flags[IsSharpenable],", ""), "single blade");
        assert!(!load("Tags = Grindstone,", &format!("{blade} item 1 tags[base:whetstone] mode:keep,"), ""), "no tool row");
        assert!(!load("Tags = Grindstone,", blade, "item 1 Base.Rope,"), "no outputs");
    }

    #[test]
    fn installed_rip_recipes_keep_their_placeholders_and_every_tagged_garment_has_a_fabric() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        for name in ["RipClothing", "RipDenimClothing"] {
            let recipe = catalog.recipes.get(&format!("Base.{name}")).unwrap_or_else(|| {
                panic!("{name} rejected: {:?}", rejected.iter().filter(|d| d.id.contains(name)).collect::<Vec<_>>())
            });
            assert!(recipe.rip_clothing && !recipe.outputs.is_empty(), "{name}");
            assert!(recipe.tags.iter().any(|tag| tag == "RemoveResultItems"), "{name}");
        }
        assert_eq!(catalog.recipes["Base.RipClothing"].inputs.len(), 1);
        assert_eq!(catalog.recipes["Base.RipDenimClothing"].inputs[0].mode, Mode::Keep);
        let items = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = items.inventory(Box::new(nec_persist::MemoryStore::new()), 1);
        let mut checked = 0;
        for (tag, fabric) in [("base:ripclothingcotton", "Cotton"), ("base:ripclothingdenim", "Denim"), ("base:ripclothingleather", "Leather")] {
            for id in 0.. {
                let Some(info) = inventory.catalog().info(id) else { break };
                if info.script.tags.iter().any(|name| name == tag) {
                    assert_eq!(info.script.kind, "clothing", "{}", info.full_type);
                    assert_eq!(info.script.fabric_type.as_deref(), Some(fabric), "{}", info.full_type);
                    checked += 1;
                }
            }
        }
        assert!(checked > 300, "{checked}");
    }

    #[test]
    fn sharpen_blade_needs_kept_blade_and_whetstone_or_file_rows() {
        let load = |rows: &str, outputs: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, OnCreate = RecipeCodeOnCreate.sharpenBlade, \
                 inputs {{ {rows} }} outputs {{ {outputs} }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        let blade = "item 1 tags[base:sharpenable] mode:keep flags[IsSharpenable],";
        let stone = "item 1 tags[base:whetstone] mode:keep flags[Prop1;MayDegradeLight],";
        assert!(load(&format!("{blade} {stone}"), ""));
        assert!(load(&format!("{blade} item 1 tags[base:file] mode:keep flags[Prop1],"), ""));
        assert!(load("item 1 tags[base:saw] mode:keep flags[IsDamaged], item 1 tags[base:file] mode:keep,", ""));
        assert!(!load(blade, ""), "needs a whetstone or file row");
        assert!(!load(stone, ""), "needs a blade row");
        assert!(!load(&format!("{blade} item 1 tags[base:whetstone] flags[Prop1],"), ""), "tool must be kept");
        assert!(!load(&format!("{blade} {stone} item 1 [Base.Rope],"), ""), "no consumed rows");
        assert!(!load(&format!("{blade} {stone}"), "item 1 Base.Rope,"), "no outputs");
        assert!(!load(&format!("item 1 tags[base:sharpenable] mode:keep, {stone}"), ""), "needs IsSharpenable or IsDamaged");
    }

    #[test]
    fn installed_head_part_recipes_are_admitted_with_their_flags() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let blocked: Vec<_> = rejected
            .iter()
            .filter(|d| matches!(&d.reason, Rejection::UnsupportedInputFlag(flags)
                if flags.split(',').any(|flag| matches!(flag, "IsHeadPart" | "InheritHeadCondition"))))
            .collect();
        assert!(blocked.is_empty(), "{blocked:?}");
        let assemble = &catalog.recipes["Base.AssembleShortImplement"];
        assert!(assemble.inputs.iter().any(|i| i.is_head_part && i.inherit_sharpness));
        let dismantle = &catalog.recipes["Base.DismantleShortImplement"];
        assert!(dismantle.inputs.iter().any(|i| i.inherit_head_condition));
    }

    #[test]
    fn oxygen_tank_callbacks_must_be_paired_with_their_tests() {
        let load = |create: &str, test: &str, row: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, OnCreate = RecipeCodeOnCreate.{create}, \
                 OnTest = RecipeCodeOnTest.{test}, inputs {{ {row} }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        let row = "item 1 tags[base:hazmatsuit;base:scba] mode:keep flags[IsNotWorn;AllowFavorite;InheritFavorite;ItemCount],";
        assert!(load("removeOxygenTank", "haveOxygenTank", row));
        assert!(!load("removeOxygenTank", "noOxygenTank", row));
        assert!(!load("addOxygenTank", "haveOxygenTank", row));
        assert!(!load("addOxygenTank", "noOxygenTank", row), "attach needs its tank row");
        // Each stock row flag is part of the shape.
        assert!(!load("removeOxygenTank", "haveOxygenTank",
            "item 1 tags[base:hazmatsuit;base:scba] mode:keep flags[AllowFavorite;InheritFavorite;ItemCount],"));
        assert!(!load("removeOxygenTank", "haveOxygenTank",
            "item 1 tags[base:scba] mode:keep flags[IsNotWorn;AllowFavorite;InheritFavorite;ItemCount],"));
    }

    #[test]
    fn installed_not_full_refills_are_admitted_and_other_not_full_rows_keep_their_gates() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let lantern = &catalog.recipes["Base.RefillHurricaneLantern"];
        assert_eq!(lantern.refill, Some(Refill::Lantern));
        assert!(lantern.inputs[0].require_not_full && lantern.inputs[0].mode == Mode::Destroy);
        assert_eq!(lantern.inputs[1].mode, Mode::Keep);
        let torch = &catalog.recipes["Base.RefillBlowTorch"];
        assert_eq!(torch.refill, Some(Refill::BlowTorch));
        assert!(torch.inputs[0].require_not_full && torch.inputs[1].require_not_empty);
        let reason = |id: &str| rejected.iter().find(|d| d.id == id).map(|d| d.reason.to_string());
        assert_eq!(catalog.recipes["Base.RefillLighter"].lighter_refill, Some(LighterRefill::Fluid));
        assert_eq!(catalog.recipes["Base.RefillLighterWithGasoline"].lighter_refill, Some(LighterRefill::Gasoline));
        assert!(catalog.recipes["Base.RefillLighter"].outputs.is_empty());
        assert!(catalog.recipes["Base.RefillLighterWithGasoline"].outputs.is_empty());
        assert!(!reason("Base.ExtractIronFromIronOre").is_some());
        assert!(!reason("Base.SmeltSmallerIronItem").unwrap_or_default().contains("IsExclusive"));
        // No NotFull row is left behind an unsupported-flag rejection.
        assert!(!rejected.iter().any(|d| matches!(&d.reason,
            Rejection::UnsupportedInputFlag(f) if f.split(',').any(|f| f == "NotFull"))));
        // Print every recipe that authors NotFull, for the live matrix.
        for id in ["Base.RechargeFilters", "Base.SmeltLargeIronItem", "Base.SmeltMediumIronItem",
            "Base.SmeltMediumPlusIronItem", "Base.SmeltSmallIronItem", "Base.SmeltLargeSteelItem",
            "Base.SmeltMediumSteelItem", "Base.SmeltMediumPlusSteelItem", "Base.SmeltSmallSteelItem",
            "Base.SmeltSmallerSteelItem"] {
            println!("NOTFULL {id}: admitted={} reason={:?}", catalog.recipes.contains_key(id), reason(id));
        }
    }

    #[test]
    fn installed_smelting_recipes_are_admitted_with_their_stock_use_increments() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let expected = [
            ("Base.ExtractIronFromIronOre", 12),
            ("Base.SmeltSmallIronItem", 1), ("Base.SmeltSmallerIronItem", 1),
            ("Base.SmeltSmallSteelItem", 1), ("Base.SmeltSmallerSteelItem", 1),
            ("Base.SmeltMediumIronItem", 2), ("Base.SmeltMediumSteelItem", 2),
            ("Base.SmeltMediumPlusIronItem", 3), ("Base.SmeltMediumPlusSteelItem", 3),
            ("Base.SmeltLargeIronItem", 4), ("Base.SmeltLargeSteelItem", 4),
        ];
        for (id, add) in expected {
            let recipe = &catalog.recipes[id];
            assert_eq!(recipe.smelt_uses, Some(add), "{id}");
            assert!(recipe.inputs[0].require_not_full && recipe.inputs[0].mode == Mode::Destroy, "{id}");
            assert_eq!(recipe.outputs.len(), 1, "{id}");
        }
        assert_eq!(catalog.recipes.values().filter(|recipe| recipe.smelt_uses.is_some()).count(), 11);
        assert!(!rejected.iter().any(|d| d.reason.to_string().contains("smeltIronOrSteel")));
        // The authored bench tags stay on the recipe for the workstation check.
        assert_eq!(catalog.recipes["Base.SmeltSmallerSteelItem"].tags, ["AdvancedFurnace"]);
        assert_eq!(catalog.recipes["Base.ExtractIronFromIronOre"].tags, ["Furnace"]);
    }

    #[test]
    fn installed_exclusive_rows_are_parsed_and_remaining_blockers_stay_honest() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        assert!(!rejected.iter().any(|d| matches!(&d.reason,
            Rejection::UnsupportedInputFlag(f) if f.split(',').any(|f| f == "IsExclusive"))));
        let admitted: Vec<_> = catalog
            .recipes
            .iter()
            .filter(|(_, r)| r.inputs.iter().any(|i| i.is_exclusive))
            .map(|(id, _)| id.as_str())
            .collect();
        println!("EXCLUSIVE admitted {}: {admitted:?}", admitted.len());
        let twine = &catalog.recipes["Base.CraftTwine"];
        assert!(twine.inputs[0].is_exclusive && twine.inputs[0].is_scaled());
        assert!(!twine.inputs[1].is_exclusive);
        // Scaled exclusive rows that also map, keep or destroy stay rejected by that constraint.
        let blocked: Vec<_> = rejected
            .iter()
            .filter(|d| matches!(d.reason, Rejection::Constraint(c) if c.contains("per-alternative")))
            .map(|d| d.id.as_str())
            .collect();
        println!("EXCLUSIVE scaled-blocked: {blocked:?}");
        // Fixed exclusive rows may now combine per-alternative amounts with mappers,
        // item counting and destroy/keep.
        for id in ["PutSeedsInPacket", "ExtractIronFromSmallerItems", "ExtractSteelFromSmallerIronItems",
            "Forge_Bar", "Forge_KeyRing", "SewHeadwrap", "SewHandwrap", "SewFootwrap", "SewNeckguard",
            "SewImprovisedBandeau", "SewImprovisedBriefs", "SewFurredHideCoat", "SewFurredHideJacket"] {
            assert!(catalog.recipes.contains_key(&format!("Base.{id}")), "{id}");
        }
        let seeds = &catalog.recipes["Base.PutSeedsInPacket"];
        let row = &seeds.inputs[0];
        assert!(row.is_exclusive && row.item_count && row.mode == Mode::Destroy);
        assert_eq!(row.mappers, ["seedType"]);
        assert_eq!(row.amount_for("Base.CarrotSeed"), 5.0);
        assert_eq!(row.amount_for("Base.PumpkinSeed"), 25.0);
        assert_eq!(row.amount_for("Base.SunflowerSeeds"), 25.0);
        assert_eq!(row.demand_slots(), 25);
        assert!(seeds.inputs[1].mappers == ["seedType"] && !seeds.inputs[1].is_scaled());
        // Mapper rows constrain each other: the packet must go with the chosen seed.
        assert!(seeds.mapper_partner_allows("seedType", "Base.CarrotSeed", "Base.CarrotBagSeed2_Empty"));
        assert!(!seeds.mapper_partner_allows("seedType", "Base.CarrotSeed", "Base.CornBagSeed_Empty"));
        // MakeJar's produce row (mapped, counted, destroyed, InheritFood) is admitted only by its callback.
        assert!(catalog.recipes.contains_key("Base.MakeJar"));
        assert!(!blocked.contains(&"Base.MakeJar"));
        // Scaled exclusive favorite inheritance is accepted; PlaceInBox still needs its callbacks.
        let ammo = &catalog.recipes["Base.place_ammo_in_box"].inputs[0];
        // Authored without ItemCount: it spends one use per item, not whole-item counts.
        assert!(ammo.is_exclusive && !ammo.item_count && ammo.allow_favorite && ammo.inherit_favorite);
        assert_eq!((ammo.count, ammo.row_amount(), ammo.demand_slots()), (20, 1, 100));
        assert_eq!(ammo.amount_for("Base.ShotgunShells"), 25.0);
        assert_eq!(ammo.amount_for("Base.Bullets9mm"), 50.0);
        assert_eq!(ammo.amount_for("Base.Bullets44"), 20.0);
        // PlaceInBox and the unpack recipes are admitted; the other genericPacking recipes are not.
        for id in ["PlaceInBox", "UnpackBox6", "UnpackBox12"] {
            assert!(catalog.recipes.contains_key(&format!("Base.{id}")), "{id}");
        }
        assert_eq!(catalog.recipes["Base.PlaceInBox"].packing, Some(Packing::Place));
        assert_eq!(catalog.recipes["Base.UnpackBox6"].packing, Some(Packing::Unpack));
        assert_eq!(catalog.recipes["Base.UnpackBox12"].packing, Some(Packing::Unpack));
        // genericPacking without OnCreate (stack/carton recipes) is admitted with its IsFull rows;
        // PlaceInBox keeps its pairing.
        for id in ["stack_items", "PackCigaretteCarton", "MakeBarbedWire", "UnpackCigarettes", "EmptySackClay"] {
            let recipe = &catalog.recipes[&format!("Base.{id}")];
            assert!(recipe.inputs.iter().any(|input| input.require_full), "{id}");
            assert_eq!(recipe.generic_packing, matches!(id, "stack_items" | "PackCigaretteCarton"), "{id}");
            assert_eq!(recipe.packing, None, "{id}");
        }
        assert!(catalog.recipes["Base.PlaceInBox"].generic_packing);
        assert!(!catalog.recipes["Base.UnpackBox6"].generic_packing);
        // Another OnCreate next to genericPacking stays unsupported.
        let mut other = Catalog::default();
        other.read_script("module Base { craftRecipe T { time = 10, OnTest = RecipeCodeOnTest.genericPacking, OnCreate = RecipeCodeOnCreate.makeCoffee, inputs { item 1 Base.Plank, } outputs { item 1 Base.Plank, } } }");
        assert!(!other.recipes.contains_key("Base.T"));
        for id in ["ExtractIronFromSmallerItems", "ExtractSteelFromSmallerIronItems", "Forge_Bar",
            "Forge_KeyRing", "Forge_Lantern", "PackBoxOfWine", "place_ammo_in_box", "PlaceInBox",
            "PutSeedsInPacket", "SewFootwrap", "SewFurredHideCoat", "SewFurredHideJacket",
            "SewHandwrap", "SewHeadwrap", "SewImprovisedBandeau", "SewImprovisedBriefs",
            "SewNeckguard", "SmeltSmallerIronItem", "SmeltSmallerSteelItem", "stack_items"] {
            let id = format!("Base.{id}");
            println!("EXCLUSIVE {id}: admitted={} reason={:?}", catalog.recipes.contains_key(&id),
                rejected.iter().find(|d| d.id == id).map(|d| d.reason.to_string()));
        }
    }

    #[test]
    fn diagnostics_report_exact_rejections_without_changing_acceptance() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let plain = Catalog::load(&assets);
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        assert_eq!(plain.recipes.len(), catalog.recipes.len());
        assert_eq!(plain.research.len(), catalog.research.len());
        assert!(rejected.iter().all(|d| !catalog.recipes.contains_key(&d.id)));
        let mut synthetic = Catalog { diagnostics: Some(Vec::new()), ..Catalog::default() };
        synthetic.read_script("module Base {
            craftRecipe UnknownFlag { time = 10,
                inputs { item 1 [Base.Plank] flags[FixtureUnknownFlag], }
                outputs { item 1 Base.Plank, }
            }
            craftRecipe UnknownCallback { time = 10, OnCreate = RecipeCodeOnCreate.fixtureUnknown,
                inputs { item 1 [Base.Plank], }
                outputs { item 1 Base.Plank, }
            }
        }");
        assert!(synthetic.recipes.is_empty());
        let diagnostics = synthetic.diagnostics.unwrap();
        assert_eq!(diagnostics.len(), 2);
        assert!(diagnostics.iter().any(|d| d.id == "Base.UnknownFlag"
            && matches!(&d.reason, Rejection::UnsupportedInputFlag(flag) if flag == "FixtureUnknownFlag")));
        assert!(diagnostics.iter().any(|d| d.id == "Base.UnknownCallback"
            && matches!(&d.reason, Rejection::UnsupportedCallback { attribute: "OnCreate", value }
                if value == "RecipeCodeOnCreate.fixtureUnknown")));
    }

    #[test]
    fn installed_electrical_dismantling_accepts_shared_flags_and_battery_callbacks() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let flashlight = &catalog.recipes["Base.DismantleElectronics"];
        assert_eq!(flashlight.battery_salvage, Some(BatterySalvage::Flashlight));
        assert!(!flashlight.inputs[0].research_input && flashlight.inputs[1].research_input);
        assert_eq!(flashlight.inputs[0].mode, Mode::Keep);
        let misc = &catalog.recipes["Base.DismantleMiscElectronics"];
        assert_eq!(misc.battery_salvage, Some(BatterySalvage::MiscElectronics));
        assert!(misc.inputs[1].research_input && misc.inputs[1].mappers == ["itemType"]);
        let insert = &catalog.recipes["Base.InsertBattery"];
        assert!(insert.battery_insert && insert.outputs.is_empty());
        let device = &catalog.recipes["Base.DismantleElectronicsDevice"];
        assert!(device.dismantle_electronics && !device.radio_craft);
        assert_eq!(device.inputs[0].mode, Mode::Destroy);
        assert!(device.inputs[0].research_input && device.inputs[0].item_count);
        assert!(device.inputs[0].alternatives.contains(&"Base.WalkieTalkieMakeShift".to_owned()));
        for id in ["Base.CraftMakeshiftRadio", "Base.CraftMakeshiftHAMRadio", "Base.CraftMakeshiftWalkieTalkie"] {
            let recipe = &catalog.recipes[id];
            assert!(recipe.radio_craft && !recipe.dismantle_electronics, "{id}");
            assert_eq!(recipe.outputs.len(), 1);
            assert!(recipe.inputs.iter().any(|input| input.mode == Mode::Keep && input.tags));
        }
        assert_eq!(catalog.recipes["Base.CraftMakeshiftRadio"].outputs[0].kind, OutputKind::Item("Base.RadioMakeShift".into()));
        assert!(rejected.iter().all(|d| !d.id.contains("Makeshift") || !d.id.contains("Radio")));
        // Flags that only these recipes needed never reappear as rejections.
        assert!(rejected.iter().all(|d| !matches!(&d.reason,
            Rejection::UnsupportedInputFlag(f) if f.split(',').any(|f| matches!(f, "NoBrokenItems" | "ResearchInput")))));
    }

    #[test]
    fn installed_per_alternative_amounts_and_dont_replace_are_accepted_exactly() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        for id in [
            "Base.AssembleSmallFramepack", "Base.AssembleLargeFramepack",
            "Base.AssembleLargeTarpFramepack", "Base.SewCrudeTarpBackpack",
            "Base.AssembleAdvancedFramepack", "Base.AssembleAdvancedLargeFramepack",
            "Base.SewHideApron", "Base.SewHideMask", "Base.MakeTwigBroom",
            "Base.SewLeatherApron", "Base.SewLeatherToolRoll", "Base.SewLeatherWaterBag",
            "Base.SewHolsterDouble", "Base.MakeCrudeKnife",
        ] {
            assert!(catalog.recipes.contains_key(id), "{id}");
        }
        let small = &catalog.recipes["Base.AssembleSmallFramepack"].inputs[0];
        assert!(small.dont_replace && small.is_scaled());
        // The authored `item 2` is only the default for unprefixed alternatives.
        // Stock then sees distinct amounts and overwrites the row amount with 1
        // (runtime: getIntAmount()=1, scale(Rope)=1, scale(DuctTape)=3).
        assert_eq!(small.count, 2);
        assert_eq!(small.amounts, [2, 2, 2, 2, 3, 1]);
        assert_eq!(small.row_amount(), 1);
        assert_eq!((small.unit_scale(), small.demand_slots()), (6, 6));
        assert_eq!(small.relative_scale("Base.DuctTape"), 3.0);
        assert_eq!(small.relative_scale("Base.Rope"), 1.0);
        assert_eq!(small.relative_scale("Base.Twine"), 2.0);
        // Stock credits min(uses / scale, uses) of the one row unit: three tape
        // uses or one rope fill it, a twine use is half, two tape uses two thirds.
        assert_eq!(small.slot_capacity("Base.DuctTape", 3), 6);
        assert_eq!(small.slot_capacity("Base.DuctTape", 4), 6);
        assert_eq!(small.slot_capacity("Base.DuctTape", 2), 4);
        assert_eq!(small.slot_capacity("Base.DuctTape", 1), 2);
        assert_eq!(small.slot_capacity("Base.Rope", 1), 6);
        assert_eq!(small.slot_capacity("Base.Twine", 1), 3);
        assert_eq!(small.slot_capacity("Base.Twine", 2), 6);
        assert_eq!(small.slot_capacity("Base.Twine", 9), 6);
        // The other installed rows normalize the same way.
        let large = catalog.recipes["Base.AssembleLargeFramepack"].inputs.iter().find(|i| i.is_scaled()).unwrap();
        assert_eq!((large.count, large.row_amount(), large.amounts.clone()), (3, 1, vec![3, 3, 3, 3, 5, 2]));
        assert_eq!((large.relative_scale("Base.DuctTape"), large.relative_scale("Base.Rope")), (5.0, 2.0));
        assert_eq!(large.relative_scale("Base.Twine"), 3.0);
        assert_eq!(large.demand_slots(), 30);
        let tarp = catalog.recipes["Base.SewCrudeTarpBackpack"].inputs.iter().find(|i| i.is_scaled()).unwrap();
        assert_eq!((tarp.count, tarp.row_amount(), tarp.demand_slots()), (2, 1, 4));
        assert_eq!(tarp.relative_scale("Base.Rope"), 2.0);
        assert_eq!(tarp.relative_scale("Base.DuctTape"), 4.0);
        // Hides: `item 1 [Large;2:Medium]` already had row amount 1.
        let hides = &catalog.recipes["Base.SewLeatherApron"].inputs.iter().find(|i| i.is_scaled()).unwrap();
        assert_eq!((hides.count, hides.row_amount(), hides.demand_slots()), (1, 1, 2));
        assert_eq!(hides.relative_scale("Base.Leather_Crude_Large_Tan"), 1.0);
        assert_eq!(hides.relative_scale("Base.Leather_Crude_Medium_Tan"), 2.0);
        assert_eq!(hides.slot_capacity("Base.Leather_Crude_Medium_Tan", 1), 1);
        assert_eq!(hides.slot_capacity("Base.Leather_Crude_Large_Tan", 1), 2);
        let plain = &catalog.recipes["Base.AssembleAdvancedFramepack"].inputs[5];
        assert!(plain.dont_replace && !plain.is_scaled() && plain.demand_slots() == 6);
        assert_eq!(plain.slot_capacity("Base.LeatherStrips", 100), 6);
        // Rows that mix quantities with other per-item behaviour stay rejected, except MakeJar's
        // produce row, which its callback admits.
        assert!(rejected.iter().all(|d| d.id != "Base.MakeJar"));
        // stack_items only needed IsFull and the genericPacking test, both of which exist now.
        assert!(catalog.recipes["Base.stack_items"].generic_packing);
        assert!(catalog.recipes.contains_key("Base.PutSeedsInPacket"));
        assert!(rejected.iter().all(|d| !matches!(&d.reason,
            Rejection::UnsupportedInputFlag(f) if f.split(',').any(|f| f == "DontReplace"))));
        let load = |row: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, inputs {{ {row} }} outputs {{ item 1 Base.Plank, }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        assert!(load("item 2 [Base.Rope;3:Base.Twine],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] mode:keep,"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[InheritCondition],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] mappers[M],"));
        // Only `IsExclusive` rows may mix amounts with item counting, destroy/keep and mappers.
        assert!(load("item 2 [Base.Rope;3:Base.Twine] mode:destroy flags[ItemCount;IsExclusive],"));
        assert!(load("item 2 [Base.Rope;3:Base.Twine] mode:keep flags[ItemCount;IsExclusive],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] mode:keep flags[IsExclusive],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritCondition],"));
        // Scaled exclusive rows may inherit favorite (and allow favorited inputs), nothing else.
        assert!(load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritFavorite;ItemCount],"));
        assert!(load("item 2 [Base.Rope;3:Base.Twine] flags[AllowFavorite;InheritFavorite;IsExclusive;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[InheritFavorite;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[InheritFavorite],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritFavorite;InheritColor;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritFavorite;InheritCondition;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritFavorite;InheritName;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;InheritFavorite;InheritFood;ItemCount],"));
        assert!(!load("item 2 [Base.Rope;3:Base.Twine] flags[IsExclusive;MayDegrade] mode:keep,"));
        assert!(!load("item 2 [Base.Rope;0:Base.Twine],"));
        assert!(!load("item 2 [Base.Rope;x:Base.Twine],"));
    }

    #[test]
    fn recipe_group_is_metadata_only_and_other_attributes_stay_rejected() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        for id in ["OpenBoxOfCannedFood", "OpenBoxOfWine", "OpenBoxOfBullets50",
            "OpenBoxOfBullets20", "OpenBoxOfShotgunShells"] {
            assert!(catalog.recipes.contains_key(&format!("Base.{id}")), "{id}");
        }
        for id in ["OpenBox100", "OpenBoxOfPaperclip", "OpenBoxOfFishingHooks"] {
            assert!(catalog.recipes.contains_key(&format!("Base.{id}")), "{id}");
        }
        // The jar box has its own unpack callback now; recipeGroup is no longer a blocker either.
        assert!(catalog.recipes.contains_key("Base.OpenBoxOfJars"));
        assert!(rejected.iter().all(|d| !matches!(&d.reason,
            Rejection::UnsupportedAttribute(k) if k.eq_ignore_ascii_case("recipeGroup"))));
        let load = |extra: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, {extra} inputs {{ item 1 [Base.Rope], }} outputs {{ item 1 Base.Plank, }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        assert!(load(""));
        assert!(load("recipeGroup = OpenBox,"));
        assert!(!load("recipeGroupX = OpenBox,"));
        assert!(!load("recipeGroup2 = OpenBox,"));
    }

    #[test]
    fn battery_insert_requires_one_kept_target_and_one_battery() {
        let load = |inputs: &str| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, OnCreate = RecipeCodeOnCreate.torchBatteryInsert,
                 inputs {{ {inputs} }} outputs {{ }} }} }}"
            ));
            catalog.recipes.contains_key("Base.Test")
        };
        assert!(load("item 1 tags[base:flashlight] mode:keep flags[IsEmpty], item 1 [Base.Battery] mode:destroy flags[ItemCount],"));
        assert!(!load("item 1 tags[base:flashlight] mode:keep, item 2 [Base.Battery] mode:destroy,"));
        assert!(!load("item 1 [Base.Flashlight] mode:keep, item 1 [Base.Screws] mode:destroy,"));
        assert!(!load("item 1 [Base.Battery] mode:destroy,"));
    }

    #[test]
    fn shipped_food_crafting_names_cover_fractional_recipe_inputs() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = crate::scripts::scan(&assets.join("scripts")).unwrap();
        let names = fs::read_to_string(assets.join("lua/shared/Translate/EN/ItemName.json")).unwrap();
        let names: HashMap<String, String> =
            serde_json::from_str(names.trim_start_matches('\u{feff}')).unwrap();
        let catalog = Catalog::load(&assets);
        let mut needed = std::collections::BTreeSet::new();
        for (key, script) in scripts.items.iter().zip(&scripts.item_scripts) {
            if script.kind != "food" || script.food.hunger_change == 0.0 {
                continue;
            }
            let full_type = format!("{}.{}", key.module, key.name);
            let eligible = catalog
                .recipes
                .values()
                .flat_map(|recipe| &recipe.inputs)
                .any(|row| {
                    row.mode == Mode::Use && !row.item_count && row.fluid.is_none()
                        && if row.tags {
                            row.alternatives.iter().any(|tag| {
                                script
                                    .tags
                                    .iter()
                                    .any(|item_tag| item_tag.eq_ignore_ascii_case(tag))
                            })
                        } else {
                            row.alternatives.contains(&full_type)
                        }
                });
            if eligible {
                needed.insert(full_type);
            }
        }
        for full_type in needed {
            assert!(names.contains_key(&full_type), "missing stock name for {full_type}");
        }
    }

    #[test]
    fn smithing_uses_category_required_skill_and_xp_only() {
        let load = |field| {
            let mut catalog = Catalog::default();
            catalog.read_script(&format!(
                "module Base {{ craftRecipe Test {{ time = 10, {field},
                 inputs {{ item 1 [Base.Log], }} outputs {{ item 1 Base.Plank, }} }} }}"
            ));
            catalog.recipes.remove("Base.Test").unwrap()
        };
        let automatic = load("AutoLearnAny = Blacksmith:2");
        assert!(!automatic.smithing);
        assert_eq!(automatic.auto_learn_any, [("Blacksmith".into(), 2)]);
        assert!(!load("AutoLearnAll = Blacksmith:2").smithing);
        assert!(load("category = Blacksmithing").smithing);
        assert!(load("SkillRequired = Blacksmith:2").smithing);
        assert!(load("xpAward = Blacksmith:2").smithing);
    }

    #[test]
    fn mapper_patterns_match_distinct_rows_in_script_order_then_use_default() {
        let mut catalog = Catalog::default();
        catalog.read_script(
            "module Base { craftRecipe Test { time = 10, NeedToBeLearn = true,
             inputs { item 2 [Base.Log] mappers[Wood], item 1 [Base.Tarp] mappers[Wood], }
             outputs { item 1 mapper:Wood, }
             itemMapper Wood {
                 Base.Plank = Base.Log;Base.Log,
                 Base.Rope = Base.Log;Base.Tarp,
                 Base.Handle = Base.Log,
                 default = Base.Nails,
             } } }",
        );
        let recipe = &catalog.recipes["Base.Test"];
        let output = &recipe.outputs[0];
        assert_eq!(
            recipe.output_type(output, &[Some("Base.Log"), Some("Base.Tarp")]),
            Some("Base.Rope")
        );
        assert_eq!(
            recipe.output_type(output, &[Some("Base.Log"), None]),
            Some("Base.Handle")
        );
        assert_eq!(
            recipe.output_type(output, &[None, Some("Base.Tarp")]),
            Some("Base.Nails")
        );
        assert_eq!(catalog.mapped_research_recipes("Base.Nails"), ["Base.Test"]);
        assert_eq!(catalog.mapped_research_recipes("Base.Rope"), ["Base.Test"]);
        assert!(catalog.mapped_research_recipes("Base.Log").is_empty());
    }

    #[test]
    fn reads_installed_inventory_and_bench_recipes() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let catalog = Catalog::load(&assets);
        let smash = &catalog.recipes["Base.SmashBottle"];
        let shafts = &catalog.recipes["Base.CarveSpear"].inputs[0].alternatives;
        assert!(shafts.iter().any(|name| name == "Base.LongStick"));
        assert!(!shafts.iter().any(|name| name == "Base.Rake"));
        assert_eq!(smash.inputs[0].mode, Mode::Destroy);
        assert_eq!(
            smash.outputs[0].kind,
            OutputKind::Item("Base.SmashedBottle".into())
        );
        assert_eq!(smash.outputs[0].count, 1);
        let flour = &catalog.recipes["Base.GrindFlour"];
        assert_eq!(flour.inputs[0].count, 12);
        assert_eq!(flour.tags, catalog.benches["crafted_02_40"]);
        let fibre = &catalog.recipes["Base.ScutchFibre"];
        assert_eq!(
            fibre.output_type(&fibre.outputs[0], &[Some("Base.HempBundleDried")]),
            Some("Base.HempScutched")
        );
        assert_eq!(
            fibre.output_type(&fibre.outputs[0], &[]),
            Some("Base.FlaxScutched")
        );
        let copy = &catalog.recipes["Base.CopyBuildingKey"];
        assert!(copy.copy_key);
        assert_eq!(copy.inputs.iter().filter(|input| input.mode == Mode::Keep).count(), 2);
        assert_eq!(copy.outputs.len(), 1);
        assert_eq!(copy.outputs[0].count, 1);
    }
}

#[cfg(test)]
mod tanning_tests {
    use super::*;

    #[test]
    fn installed_tan_leather_is_an_ordinary_bench_recipe_with_a_mapped_output_and_bowl() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let (catalog, rejected) = Catalog::load_with_diagnostics(&assets);
        let recipe = catalog.recipes.get("Base.TanLeather").unwrap_or_else(|| {
            panic!("TanLeather rejected: {:?}", rejected.iter().filter(|d| d.id.contains("TanLeather")).collect::<Vec<_>>())
        });
        assert_eq!(recipe.tags, ["TanLeather"]);
        assert_eq!(recipe.inputs.len(), 2);
        assert_eq!(recipe.outputs.len(), 2);
        assert!(matches!(&recipe.outputs[0].kind, OutputKind::Mapper(name) if name == "TanLeatherMapper"));
        assert!(catalog.benches.values().any(|recipes| recipes.iter().any(|name| name == "TanLeather")));
        // The overlay style is only admitted for that authored pairing.
        let mut other = Catalog::default();
        other.read_script("module Base { craftRecipe T { time = 10, Tags = Other, overlayStyle = Leather, \
            inputs { item 1 [Base.Rope], } outputs { item 1 Base.Twine, } } }");
        assert!(!other.recipes.contains_key("Base.T"));
    }
}
