//! A DAT file is a list of load descriptors (destination address, element width, element count); a `Dat*` column is one table or one lane of an interleaved table.

use std::sync::Arc;

use bwrapi_layout::dat::*;
use bwrapi_layout::Layout;
use bwrapi_memory::{ProcessMemory, ProcessMemoryExt};

use crate::columns::{Table, Text, Text256};
use crate::engine::Target;
use crate::tables::*;
use bwrapi_layout::unit_type;

pub(crate) struct Field {
    pub descriptor: usize,
    pub lane: usize,
    pub lanes: usize,
    /// The file holds values only for the rows from here on.
    pub first_row: usize,
}

fn plain(descriptors: impl IntoIterator<Item = usize>) -> Vec<Field> {
    descriptors.into_iter().map(|descriptor| Field { descriptor, lane: 0, lanes: 1, first_row: 0 }).collect()
}

const FIRST_BUILDING: usize = unit_type::COMMAND_CENTER as usize;

const fn count(descriptors: std::ops::Range<usize>) -> usize {
    descriptors.end - descriptors.start
}

const _: () = {
    const UNIT_BOX_FIELDS: usize = 2 + 2 + 4;
    assert!(count(UNIT_DESCRIPTORS_BEFORE_BOXES) + UNIT_BOX_FIELDS + count(UNIT_DESCRIPTORS_AFTER_BOXES) == DatUnits::COLUMNS.len());
    assert!(count(WEAPON_DESCRIPTORS) == DatWeapons::COLUMNS.len());
    assert!(count(UPGRADE_DESCRIPTORS) == DatUpgrades::COLUMNS.len());
    assert!(count(TECH_DESCRIPTORS) == DatTech::COLUMNS.len());
    assert!(count(FLINGY_DESCRIPTORS) == DatFlingy::COLUMNS.len());
    assert!(count(SPRITE_DESCRIPTORS) == DatSprites::COLUMNS.len());
    assert!(count(IMAGE_DESCRIPTORS) == DatImages::COLUMNS.len());
    assert!(count(ORDER_DESCRIPTORS) == DatOrders::COLUMNS.len());
};

fn units() -> Vec<Field> {
    let lane = |descriptor, lane, lanes, first_row| Field { descriptor, lane, lanes, first_row };
    let mut fields = plain(UNIT_DESCRIPTORS_BEFORE_BOXES);
    fields[UNIT_INFESTATION_DESCRIPTOR].first_row = FIRST_BUILDING;
    fields.extend([
        lane(UNIT_PLACEMENT_BOX_DESCRIPTOR, 0, 2, 0),
        lane(UNIT_PLACEMENT_BOX_DESCRIPTOR, 1, 2, 0),
        lane(UNIT_ADDON_POSITION_DESCRIPTOR, 0, 2, FIRST_BUILDING),
        lane(UNIT_ADDON_POSITION_DESCRIPTOR, 1, 2, FIRST_BUILDING),
    ]);
    fields.extend((0..4).map(|part| lane(UNIT_DIMENSIONS_DESCRIPTOR, part, 4, 0)));
    fields.extend(plain(UNIT_DESCRIPTORS_AFTER_BOXES));
    fields
}

fn sprites() -> Vec<Field> {
    let mut fields = plain(SPRITE_DESCRIPTORS);
    for descriptor in SPRITE_SELECTABLE_DESCRIPTORS {
        fields[descriptor].first_row = SPRITE_FIRST_SELECTABLE;
    }
    fields
}

macro_rules! load {
    ($done:ident, $wanted:ident, $bit:expr, $slot:expr, $table:expr) => {
        if $wanted & $bit != 0 {
            if let Some(table) = $table {
                $slot = Arc::new(table);
                $done |= $bit;
            }
        }
    };
}

fn dat_source(layout: &Layout, source: u64) -> Option<(usize, Vec<Field>)> {
    let dat = &layout.dat;
    Some(match source {
        source::DAT_UNITS => (dat.units, units()),
        source::DAT_WEAPONS => (dat.weapons, plain(WEAPON_DESCRIPTORS)),
        source::DAT_UPGRADES => (dat.upgrades, plain(UPGRADE_DESCRIPTORS)),
        source::DAT_TECH => (dat.tech, plain(TECH_DESCRIPTORS)),
        source::DAT_FLINGY => (dat.flingy, plain(FLINGY_DESCRIPTORS)),
        source::DAT_SPRITES => (dat.sprites, sprites()),
        source::DAT_IMAGES => (dat.images, plain(IMAGE_DESCRIPTORS)),
        source::DAT_ORDERS => (dat.orders, plain(ORDER_DESCRIPTORS)),
        _ => return None,
    })
}

pub(super) fn read(target: &Target, wanted: u64, tables: &mut MatchTables) -> u64 {
    let mut done = 0;
    load!(done, wanted, source::SOUND_EFFECTS, tables.sound_effects, sound_effects(target));
    load!(done, wanted, source::DAT_UNITS, tables.dat_units, dat_table(target, source::DAT_UNITS));
    load!(done, wanted, source::DAT_WEAPONS, tables.dat_weapons, dat_table(target, source::DAT_WEAPONS));
    load!(done, wanted, source::DAT_UPGRADES, tables.dat_upgrades, dat_table(target, source::DAT_UPGRADES));
    load!(done, wanted, source::DAT_TECH, tables.dat_tech, dat_table(target, source::DAT_TECH));
    load!(done, wanted, source::DAT_FLINGY, tables.dat_flingy, dat_table(target, source::DAT_FLINGY));
    load!(done, wanted, source::DAT_SPRITES, tables.dat_sprites, dat_table(target, source::DAT_SPRITES));
    load!(done, wanted, source::DAT_IMAGES, tables.dat_images, dat_table(target, source::DAT_IMAGES));
    load!(done, wanted, source::DAT_ORDERS, tables.dat_orders, dat_table(target, source::DAT_ORDERS));
    done
}

const ELEMENT_LIMIT: usize = 1 << 12;

struct Descriptor {
    destination: usize,
    element: usize,
    elements: usize,
}

fn descriptor_at(raw: &[u8], index: usize, layout: &Layout) -> Option<Descriptor> {
    let (width, stride) = (layout.pointer_bytes, layout.dat.descriptor_bytes);
    let at = index * stride;
    let destination = bwrapi_layout::read_pointer(raw, at, width)?;
    let element = u32::from_le_bytes(raw.get(at + width..at + width + 4)?.try_into().ok()?) as usize;
    let elements = u32::from_le_bytes(raw.get(at + width + 4..at + width + 8)?.try_into().ok()?) as usize;
    (elements <= ELEMENT_LIMIT).then_some(Descriptor { destination, element, elements })
}

fn dat_table<T: Table + Default>(target: &Target, source: u64) -> Option<T> {
    let (array, fields) = dat_source(target.layout, source)?;
    let mut table = T::default();
    let stride = target.layout.dat.descriptor_bytes;
    let count = fields.iter().map(|field| field.descriptor + 1).max().unwrap_or(0);
    let mut raw = vec![0; count * stride];
    target.read_module(array, &mut raw).ok()?;
    let descriptor = |index: usize| descriptor_at(&raw, index, target.layout);
    let rows =
        fields.iter().filter_map(|field| descriptor(field.descriptor).map(|found| field.first_row + found.elements / field.lanes)).max().unwrap_or(0);
    table.set_rows(rows);
    let mut values = Vec::new();
    for (column, field) in fields.iter().enumerate() {
        let Some(Descriptor { destination, element, elements }) = descriptor(field.descriptor) else { continue };
        if destination == 0 || element != T::COLUMNS[column].kind.bytes() {
            continue;
        }
        values.resize(element * elements, 0);
        target.read(destination, &mut values).ok()?;
        let into = table.column_mut_ptr(column);
        for row in 0..elements / field.lanes {
            let from = (row * field.lanes + field.lane) * element;
            // `set_rows` sized every column for the longest one.
            unsafe { std::ptr::copy_nonoverlapping(values.as_ptr().add(from), into.add((field.first_row + row) * element), element) };
        }
    }
    Some(table)
}

const SOUND_EFFECT_LIMIT: usize = 1 << 16;

fn sound_effects(target: &Target) -> Option<SoundEffects> {
    let mut table = SoundEffects::default();
    let sound = &target.layout.sound;
    let width = target.layout.pointer_bytes;
    let (entries, count) = (target.module_word(sound.table)?, target.module_word(sound.count)?);
    let count = count.min(SOUND_EFFECT_LIMIT);
    let mut raw = vec![0; count * sound.entry_bytes];
    target.read(entries, &mut raw).ok()?;
    for (id, entry) in raw.chunks_exact(sound.entry_bytes).enumerate() {
        let name = sound.name_offset;
        let (Some(data), Some(length)) = (bwrapi_layout::read_pointer(entry, name, width), bwrapi_layout::read_pointer(entry, name + width, width))
        else {
            continue;
        };
        let length = length.min(255);
        let mut text = [0; 256];
        // A short name lives in the entry itself, a long one on the heap.
        let inside = data.checked_sub(entries).filter(|at| at + length <= raw.len());
        let read = match inside {
            Some(at) => {
                text[..length].copy_from_slice(&raw[at..at + length]);
                true
            }
            None => target.read(data, &mut text[..length]).is_ok(),
        };
        table.id.push(id as u32);
        table.name.push(if read { Text::from_game(&text[..length]) } else { Text256::default() });
    }
    Some(table)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatCell {
    pub address: usize,
    pub bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatCellError {
    /// No such table, column or row, or the game's column is not as wide as the table's.
    Rejected,
    /// The game's descriptors could not be read or have no destination yet.
    Unavailable,
}

/// Address of the cell at `row` of column `column` of the DAT table of `source` (a `DAT_*` source bit), found through the descriptors the table is read from.
pub fn dat_cell(memory: &dyn ProcessMemory, layout: &Layout, source: u64, column: usize, row: usize) -> Result<DatCell, DatCellError> {
    let (array, fields) = dat_source(layout, source).ok_or(DatCellError::Rejected)?;
    let field = fields.get(column).ok_or(DatCellError::Rejected)?;
    let bytes = TABLES[source.trailing_zeros() as usize].columns[column].kind.bytes();
    let mut raw = vec![0; (field.descriptor + 1) * layout.dat.descriptor_bytes];
    memory.read_module(array, &mut raw).map_err(|_| DatCellError::Unavailable)?;
    let Descriptor { destination, element, elements } = descriptor_at(&raw, field.descriptor, layout).ok_or(DatCellError::Unavailable)?;
    if destination == 0 {
        return Err(DatCellError::Unavailable);
    }
    let index = row.checked_sub(field.first_row).filter(|index| index * field.lanes + field.lane < elements);
    match index {
        Some(index) if element == bytes => Ok(DatCell { address: destination + (index * field.lanes + field.lane) * element, bytes }),
        _ => Err(DatCellError::Rejected),
    }
}

/// A `SET_DAT` names a cell of a DAT table: `type_id` is a `DAT_*` table number (the bit number of its source), `slot` a
/// column of it, `x` a row and `y` the value for the column's width.
pub fn check_dat_write(command: &crate::command::UnitCommand) -> Result<(), crate::command::Refusal> {
    use crate::command::Refusal;
    use crate::tables::{source, TABLES};
    let table = (command.type_id as usize).checked_sub(source::DAT_UNITS.trailing_zeros() as usize);
    let table = table.filter(|index| *index < 8).map(|_| &TABLES[command.type_id as usize]);
    let Some(table) = table else { return Err(Refusal::DatTable) };
    let Some(column) = table.columns.get(command.slot as usize) else { return Err(Refusal::DatColumn) };
    if command.x < 0 {
        return Err(Refusal::DatRow);
    }
    let fits = match column.kind.bytes() {
        1 => (0..=0xff).contains(&command.y),
        2 => (0..=0xffff).contains(&command.y),
        _ => true,
    };
    if fits {
        Ok(())
    } else {
        Err(Refusal::DatValue)
    }
}
