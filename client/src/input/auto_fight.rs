//! Auto fight: while on, the player fights the nearest monster it is told to hunt, picks up what lies close by
//! between fights, and drinks a healing potion when HP runs low. Select+X turns it on and off, `/autofight`
//! sets which monsters it hunts (by name or monster id; none listed hunts all), Select+Y adds the targeted
//! monster's kind to the list. A monster attacking the player is fought whatever the list says. Moving with the
//! stick, dying or changing maps turns it off.
//!
//! The client only knows a monster's name once it asked the server, so while a list of names is set, names of
//! nearby monsters are asked for and learned per kind (`job`), and every monster of a learned kind matches.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::App;
use nostalre_game::app_state::AppState;
use nostalre_game::entity::EntityType;
use nostalre_game::event::GameEvent;

/// How often auto fight looks around
const THINK_EVERY: Duration = Duration::from_millis(250);
/// Cells around the player a monster to hunt is looked for in
const HUNT_CELLS: i32 = 14;
/// Cells around the player loot is picked up from, between fights
const LOOT_CELLS: i32 = 4;
/// HP percent under which a potion is drunk
const HEAL_PERCENT: u32 = 35;
/// Time between two potions, so one still on its way is not followed by another
const POTION_EVERY: Duration = Duration::from_millis(1200);
/// A monster fought this long is given up on (it cannot be reached or hit)
const GIVE_UP_AFTER: Duration = Duration::from_secs(20);
/// A monster given up on is left alone this long
const SKIP_FOR: Duration = Duration::from_secs(30);
/// Names asked for each look around, at most
const NAME_REQUESTS: usize = 3;

/// Healing potions, the cheapest first: Red, Orange, Yellow, White Potion, then the condensed ones
const HEAL_ITEMS: [u32; 7] = [501, 502, 503, 504, 545, 546, 547];

/// One monster to hunt: a name (lower case) or a monster id
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prey {
    Name(String),
    Id(u16),
}

impl Prey {
    /// `"Poring"` or `"1002"`
    fn parse(word: &str) -> Option<Self> {
        let word = word.trim();
        if word.is_empty() {
            return None;
        }
        Some(match word.parse::<u16>() {
            Ok(id) => Prey::Id(id),
            Err(_) => Prey::Name(word.to_lowercase()),
        })
    }
}

impl std::fmt::Display for Prey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Prey::Name(name) => f.write_str(name),
            Prey::Id(id) => write!(f, "#{id}"),
        }
    }
}

/// What `/autofight` asked for
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoFightCommand {
    /// No argument: turn it on or off
    Toggle,
    /// `all`: hunt every monster
    HuntAll,
    /// `list`: say what it hunts
    Show,
    /// Names or ids, comma separated: hunt only these
    Hunt(Vec<Prey>),
}

impl AutoFightCommand {
    pub(crate) fn parse(args: &str) -> Self {
        let args = args.trim();
        match args.to_lowercase().as_str() {
            "" => Self::Toggle,
            "all" | "any" | "clear" => Self::HuntAll,
            "list" | "show" => Self::Show,
            _ => {
                let prey: Vec<_> = args.split(',').filter_map(Prey::parse).collect();
                if prey.is_empty() {
                    Self::Toggle
                } else {
                    Self::Hunt(prey)
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct AutoFight {
    pub(crate) on: bool,
    /// Monsters to hunt; empty hunts all
    pub(crate) prey: Vec<Prey>,
    /// Monster names learned so far, lower case, by kind
    names: HashMap<u16, String>,
    next_think: Option<Instant>,
    last_potion: Option<Instant>,
    /// The monster fought now, and since when
    fighting: Option<(u32, Instant)>,
    /// Monsters given up on, until when
    skipped: HashMap<u32, Instant>,
    /// The map it was turned on in
    map: Option<String>,
}

impl AutoFight {
    /// Whether a monster of kind `job` is hunted: `None` while that depends on a name not known yet
    fn hunts(&self, job: u16) -> Option<bool> {
        if self.prey.is_empty() {
            return Some(true);
        }
        let mut unknown = false;
        for prey in &self.prey {
            match prey {
                Prey::Id(id) if *id == job => return Some(true),
                Prey::Id(_) => {}
                Prey::Name(name) => match self.names.get(&job) {
                    Some(known) if known == name => return Some(true),
                    Some(_) => {}
                    None => unknown = true,
                },
            }
        }
        if unknown { None } else { Some(false) }
    }

    fn learn(&mut self, job: u16, name: &str) {
        self.names
            .entry(job)
            .or_insert_with(|| name.trim().to_lowercase());
    }

    /// Adds a kind to the list, or takes it off when it is there; true when it was added
    fn toggle_prey(&mut self, prey: Prey) -> bool {
        if let Some(i) = self.prey.iter().position(|p| *p == prey) {
            self.prey.remove(i);
            false
        } else {
            self.prey.push(prey);
            true
        }
    }

    fn describe(&self) -> String {
        if self.prey.is_empty() {
            "every monster".to_string()
        } else {
            self.prey
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// Chebyshev distance in cells, how RO measures range
fn cells(a: (u16, u16), b: (u16, u16)) -> i32 {
    (a.0 as i32 - b.0 as i32)
        .abs()
        .max((a.1 as i32 - b.1 as i32).abs())
}

impl App {
    fn auto_fight_say(&mut self, text: String) {
        self.windows.chat_window.add_system(text);
    }

    pub(crate) fn set_auto_fight(&mut self, on: bool) {
        let fight = &mut self.gamepad.auto_fight;
        if fight.on == on {
            return;
        }
        fight.on = on;
        fight.fighting = None;
        fight.skipped.clear();
        fight.next_think = None;
        fight.map = self.game.session.current_map.clone();
        if on {
            let hunts = fight.describe();
            self.auto_fight_say(format!("Auto fight on: hunting {hunts}."));
        } else {
            self.stop_attacking();
            self.auto_fight_say("Auto fight off.".to_string());
        }
    }

    pub(crate) fn toggle_auto_fight(&mut self) {
        let on = !self.gamepad.auto_fight.on;
        self.set_auto_fight(on);
    }

    pub(crate) fn auto_fight_command(&mut self, command: AutoFightCommand) {
        match command {
            AutoFightCommand::Toggle => self.toggle_auto_fight(),
            AutoFightCommand::HuntAll => {
                self.gamepad.auto_fight.prey.clear();
                self.auto_fight_say("Auto fight hunts every monster.".to_string());
            }
            AutoFightCommand::Show => {
                let fight = &self.gamepad.auto_fight;
                let state = if fight.on { "on" } else { "off" };
                let hunts = fight.describe();
                self.auto_fight_say(format!("Auto fight is {state}, hunting {hunts}."));
            }
            AutoFightCommand::Hunt(prey) => {
                self.gamepad.auto_fight.prey = prey;
                self.gamepad.auto_fight.fighting = None;
                let hunts = self.gamepad.auto_fight.describe();
                self.auto_fight_say(format!("Auto fight hunts {hunts}."));
                self.set_auto_fight(true);
            }
        }
    }

    /// Select+Y: the targeted monster's kind (the one fought, else the nearest) goes on the list, or off it
    pub(crate) fn auto_fight_mark_target(&mut self) {
        let entities = &self.game.world.entities;
        let Some(player) = entities.player() else {
            return;
        };
        let from = player.movement.cell_position();
        let target = self
            .game
            .combat
            .attack_target_id
            .and_then(|id| entities.get(id))
            .filter(|e| e.entity_type == EntityType::Monster)
            .or_else(|| {
                entities
                    .iter()
                    .filter(|e| e.entity_type == EntityType::Monster && !e.is_pet && e.is_alive())
                    .min_by_key(|e| cells(from, e.movement.cell_position()))
            });
        let Some(target) = target else {
            self.auto_fight_say("No monster to hunt around.".to_string());
            return;
        };
        let (job, name) = (target.job, target.name.clone());
        let prey = match &name {
            Some(name) => {
                self.gamepad.auto_fight.learn(job, name);
                Prey::Name(name.trim().to_lowercase())
            }
            None => Prey::Id(job),
        };
        let label = name.unwrap_or_else(|| format!("monster #{job}"));
        if self.gamepad.auto_fight.toggle_prey(prey) {
            self.auto_fight_say(format!("Auto fight hunts {label} too."));
        } else {
            let hunts = self.gamepad.auto_fight.describe();
            self.auto_fight_say(format!("{label} taken off the hunt; now {hunts}."));
        }
    }

    /// Once per frame, after the pad's buttons: one look around every `THINK_EVERY`
    pub(crate) fn auto_fight_frame(&mut self, now: Instant) {
        self.windows.hud.input.auto_fight = self.gamepad.auto_fight.on;
        if !self.gamepad.auto_fight.on {
            return;
        }
        if self.game.session.app_state != AppState::InGame {
            self.gamepad.auto_fight.on = false;
            return;
        }
        if self.game.session.player_dead {
            self.set_auto_fight(false);
            return;
        }
        if self.game.session.current_map != self.gamepad.auto_fight.map {
            self.set_auto_fight(false);
            return;
        }
        let fight = &mut self.gamepad.auto_fight;
        if fight.next_think.is_some_and(|at| now < at) {
            return;
        }
        fight.next_think = Some(now + THINK_EVERY);
        fight.skipped.retain(|_, until| *until > now);
        // a window that takes the buttons, or a skill waiting for its target: leave the player alone
        if self.windows.menu.is_open()
            || self.windows.npc_dialog.dialog.is_open()
            || self.windows.npc_shop.shop.is_open()
            || self.game.pending_casts.pending_skill_target.is_some()
            || self.player_hidden()
        {
            return;
        }
        self.auto_fight_learn_names();
        self.auto_fight_heal(now);
        if self.auto_fight_busy(now) {
            return;
        }
        if self.auto_fight_loot() {
            return;
        }
        self.auto_fight_hunt(now);
    }

    /// Learns the names nearby monsters carry and asks for a few that are missing, while names are hunted
    fn auto_fight_learn_names(&mut self) {
        let mut learned = Vec::new();
        let mut ask = Vec::new();
        let wants_names = self
            .gamepad
            .auto_fight
            .prey
            .iter()
            .any(|p| matches!(p, Prey::Name(_)));
        let entities = &self.game.world.entities;
        let Some(from) = entities.player().map(|p| p.movement.cell_position()) else {
            return;
        };
        for e in entities.iter() {
            if e.entity_type != EntityType::Monster || e.is_pet {
                continue;
            }
            match &e.name {
                Some(name) => learned.push((e.job, name.clone())),
                None if wants_names
                    && !e.name_requested
                    && !self.gamepad.auto_fight.names.contains_key(&e.job)
                    && cells(from, e.movement.cell_position()) <= HUNT_CELLS =>
                {
                    // one request per kind is enough
                    if !ask.iter().any(|&(_, job)| job == e.job) {
                        ask.push((e.id, e.job));
                    }
                }
                None => {}
            }
        }
        for (job, name) in learned {
            self.gamepad.auto_fight.learn(job, &name);
        }
        for (id, _) in ask.into_iter().take(NAME_REQUESTS) {
            if let Some(e) = self.game.world.entities.get_mut(id) {
                e.name_requested = true;
            }
            self.channel
                .send_packet(nostalre_network::build_reqname_packet(
                    id,
                    self.active_packetver,
                ));
        }
    }

    /// Drinks the cheapest healing potion carried when HP is low
    fn auto_fight_heal(&mut self, now: Instant) {
        let character = &self.game.character;
        if character.max_hp == 0 || character.hp * 100 >= character.max_hp * HEAL_PERCENT {
            return;
        }
        if self
            .gamepad
            .auto_fight
            .last_potion
            .is_some_and(|at| now.duration_since(at) < POTION_EVERY)
        {
            return;
        }
        let inventory = &character.inventory;
        let Some(index) = HEAL_ITEMS
            .iter()
            .find_map(|&id| inventory.find_by_item_id(id).map(|item| item.index))
        else {
            return;
        };
        self.gamepad.auto_fight.last_potion = Some(now);
        self.pending_events.push(GameEvent::RequestUseItem { index });
    }

    /// Still fighting a live monster, or on the way to loot: true. Gives up on a fight that went on too long
    fn auto_fight_busy(&mut self, now: Instant) -> bool {
        if self.game.pending_casts.pending_pickup_item_id.is_some_and(|id| {
            self.game.world.floor_items.contains_key(&id)
        }) {
            return true;
        }
        let target = self.game.combat.attack_target_id.filter(|&id| {
            self.game
                .world
                .entities
                .get(id)
                .is_some_and(|e| e.is_alive())
        });
        let fight = &mut self.gamepad.auto_fight;
        let Some(id) = target else {
            fight.fighting = None;
            return false;
        };
        match fight.fighting {
            Some((fought, since)) if fought == id => {
                if now.duration_since(since) < GIVE_UP_AFTER {
                    return true;
                }
                fight.skipped.insert(id, now + SKIP_FOR);
                fight.fighting = None;
                self.stop_attacking();
                false
            }
            _ => {
                fight.fighting = Some((id, now));
                true
            }
        }
    }

    /// Picks up the closest item lying within `LOOT_CELLS`; false when none does
    fn auto_fight_loot(&mut self) -> bool {
        let Some(from) = self
            .game
            .world
            .entities
            .player()
            .map(|p| p.movement.cell_position())
        else {
            return false;
        };
        let closest = self
            .game
            .world
            .floor_items
            .values()
            .map(|item| (item.id, cells(from, (item.x as u16, item.y as u16))))
            .filter(|&(_, d)| d <= LOOT_CELLS)
            .min_by_key(|&(_, d)| d)
            .map(|(id, _)| id);
        let Some(id) = closest else {
            return false;
        };
        self.game.combat.attack_target_id = None;
        self.game.pending_casts.pending_pickup_item_id = Some(id);
        self.check_pending_pickup();
        true
    }

    /// Attacks the monster to fight: one attacking the player first, else the nearest hunted one
    fn auto_fight_hunt(&mut self, now: Instant) {
        let entities = &self.game.world.entities;
        let Some(player) = entities.player() else {
            return;
        };
        let (me, from) = (player.id, player.movement.cell_position());
        let fight = &self.gamepad.auto_fight;
        let pick = entities
            .iter()
            .filter(|e| {
                e.entity_type == EntityType::Monster
                    && !e.is_pet
                    && e.is_alive()
                    && !fight.skipped.contains_key(&e.id)
            })
            .filter_map(|e| {
                let distance = cells(from, e.movement.cell_position());
                if distance > HUNT_CELLS {
                    return None;
                }
                let attacking = e.target_gid == Some(me);
                (attacking || fight.hunts(e.job) == Some(true)).then_some((!attacking, distance, e.id))
            })
            .min()
            .map(|(_, _, id)| id);
        let Some(id) = pick else {
            return;
        };
        self.initiate_attack(id);
        if self.game.combat.attack_target_id == Some(id) {
            self.gamepad.auto_fight.fighting = Some((id, now));
        } else {
            // no swing and no way there
            self.gamepad.auto_fight.skipped.insert(id, now + SKIP_FOR);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_reads_names_ids_and_words() {
        assert_eq!(AutoFightCommand::parse(""), AutoFightCommand::Toggle);
        assert_eq!(AutoFightCommand::parse(" ALL "), AutoFightCommand::HuntAll);
        assert_eq!(AutoFightCommand::parse("list"), AutoFightCommand::Show);
        assert_eq!(
            AutoFightCommand::parse("Poring, Lunatic ,1063,"),
            AutoFightCommand::Hunt(vec![
                Prey::Name("poring".into()),
                Prey::Name("lunatic".into()),
                Prey::Id(1063),
            ])
        );
        assert_eq!(AutoFightCommand::parse(" , "), AutoFightCommand::Toggle);
    }

    #[test]
    fn an_empty_list_hunts_all() {
        let fight = AutoFight::default();
        assert_eq!(fight.hunts(1002), Some(true));
    }

    #[test]
    fn names_match_once_learned_and_ids_at_once() {
        let mut fight = AutoFight {
            prey: vec![Prey::Name("poring".into()), Prey::Id(1063)],
            ..Default::default()
        };
        assert_eq!(fight.hunts(1063), Some(true));
        // Poring's kind is not known yet
        assert_eq!(fight.hunts(1002), None);
        fight.learn(1002, "Poring ");
        fight.learn(1113, "Drops");
        assert_eq!(fight.hunts(1002), Some(true));
        assert_eq!(fight.hunts(1113), Some(false));
    }

    #[test]
    fn an_id_list_never_waits_on_names() {
        let fight = AutoFight {
            prey: vec![Prey::Id(1063)],
            ..Default::default()
        };
        assert_eq!(fight.hunts(1002), Some(false));
    }

    #[test]
    fn marking_a_kind_twice_takes_it_off() {
        let mut fight = AutoFight::default();
        assert!(fight.toggle_prey(Prey::Name("poring".into())));
        assert_eq!(fight.describe(), "poring");
        assert!(!fight.toggle_prey(Prey::Name("poring".into())));
        assert_eq!(fight.describe(), "every monster");
    }
}
