use super::*;
use bwrapi_engine::fake::{encode_pointer, FakeMemory};

const COMMANDS: usize = 256;
/// Sort entries this process can point from: a 64-bit address after the layer, whatever the layout's own width.
const ENTRY_BYTES: usize = 16;

/// Draw commands of one layout in memory the way the game's queue holds them: commands, a sort list naming them and
/// their quads' vertices.
struct FakeQueue {
    layout: &'static Layout,
    commands: Vec<u64>,
    sort: Vec<u64>,
    vertices: Vec<f32>,
    count: usize,
}

impl FakeQueue {
    fn new(layout: &'static Layout) -> Self {
        let render = &layout.render;
        Self {
            layout,
            commands: vec![0; COMMANDS * render.command_bytes / 8],
            sort: vec![0; COMMANDS * ENTRY_BYTES / 8],
            vertices: Vec::with_capacity(COMMANDS * 16),
            count: 0,
        }
    }

    fn scene(&self) -> SceneLayout {
        self.layout.render.scene.unwrap()
    }

    /// A command of `shader` on `target` and `layer` with `vertices` vertices of a quad over (left, bottom, right, top).
    fn command(&mut self, target: u32, layer: u16, shader: u32, quad: [f32; 4], constants: [f32; 20], vertices: u32) -> usize {
        let render = &self.layout.render;
        let fields = &render.command;
        let width = self.layout.pointer_bytes;
        let offset = self.vertices.len() * 4;
        let [left, bottom, right, top] = quad;
        for (x, y) in [(left, bottom), (left, top), (right, bottom), (right, top)] {
            self.vertices.extend([x, y, 0.0, 0.0]);
        }
        let command = self.commands.as_mut_ptr() as usize + self.count * render.command_bytes;
        let entry = self.sort.as_mut_ptr() as usize + self.count * ENTRY_BYTES;
        unsafe {
            std::ptr::write_unaligned((command + fields.render_target) as *mut u32, target);
            std::ptr::write_unaligned((command + fields.shader) as *mut u32, shader);
            std::ptr::write_unaligned((command + fields.vertex_count) as *mut u32, vertices);
            std::ptr::write_unaligned((command + fields.used_count) as *mut u32, vertices);
            crate::slots::write_word(command + fields.vertex_offset, offset, width);
            for (i, value) in constants.into_iter().enumerate() {
                std::ptr::write_unaligned((command + fields.constants + i * 4) as *mut f32, value);
            }
            std::ptr::write_unaligned(entry as *mut u16, layer);
            std::ptr::write_unaligned((entry + 8) as *mut u64, command as u64);
        }
        self.count += 1;
        command
    }

    fn quad(&mut self, target: u32, layer: u16, shader: u32, quad: [f32; 4], constants: [f32; 20]) -> usize {
        self.command(target, layer, shader, quad, constants, 4)
    }

    fn queue(&self) -> Queue {
        Queue {
            sort: self.sort.as_ptr() as usize,
            len: self.count,
            entry_bytes: ENTRY_BYTES,
            entry_pointer_bytes: 8,
            width: self.layout.pointer_bytes,
            vertices: self.vertices.as_ptr() as usize,
            vertex_bytes: self.vertices.len() * 4,
        }
    }

    fn edit(&self, plan: &Plan, dialog_rects: &[(u32, [f32; 4])], images: &[UnitImage]) -> Option<Cursor> {
        let scene = self.scene();
        unsafe { edit(plan, &scene, &self.layout.render, &self.queue(), dialog_rects, images, &SCREEN) }
    }

    fn shown(&self, command: usize) -> bool {
        unsafe { u32_at(command + self.layout.render.command.vertex_count) != 0 }
    }

    fn constants(&self, command: usize, from: usize) -> Rgba {
        std::array::from_fn(|i| unsafe { f32_at(command + self.layout.render.command.constants + (from + i) * 4) })
    }

    fn quad_of(&self, command: usize) -> [f32; 4] {
        let offset = unsafe { read_word(command + self.layout.render.command.vertex_offset, self.layout.pointer_bytes) };
        unsafe { quad_box(&self.scene(), self.vertices.as_ptr() as usize, offset) }
    }
}

const SCREEN: Screen = Screen { size: [1280.0, 960.0], game_width: 640.0, game_height: 480.0, map: [0.0, 0.0, 640.0, 480.0] };

fn layouts() -> [&'static Layout; 2] {
    [&Layout::X64, &Layout::X86]
}

fn plain() -> [f32; 20] {
    let mut constants = [0.0; 20];
    constants[..4].fill(1.0);
    constants
}

fn overlay(color: Rgba) -> [f32; 20] {
    let mut constants = plain();
    constants[4..8].copy_from_slice(&color);
    constants
}

fn picture(number: u32, player: Rgba) -> [f32; 20] {
    let mut constants = plain();
    constants[8..12].copy_from_slice(&player);
    constants[12] = number as f32;
    constants
}

const SHADOW: Rgba = [0.0, 0.0, 0.0, 0.5];
const GREEN: Rgba = [0.14, 0.6, 0.14, 1.0];
const RED: Rgba = [0.8, 0.0, 0.0, 1.0];
const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

#[test]
fn hidden_parts_drop_only_their_own_commands() {
    for layout in layouts() {
        let mut fake = FakeQueue::new(layout);
        let s = fake.scene();
        let text_shader = layout.render.text_shader;
        let frame = fake.quad(render_target::SCREEN, s.console_frame_layer, 0, [0.0, 0.0, 1.0, 0.35], plain());
        let panel = fake.quad(render_target::SCREEN, s.console_frame_layer + 1, 0, [0.2, 0.0, 0.7, 0.27], plain());
        let time_box = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, 0, [0.47, 0.21, 0.61, 0.26], plain());
        let time = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, text_shader, [0.52, 0.21, 0.57, 0.25], plain());
        let shadow = fake.quad(render_target::WORLD, s.sprite_layer, s.overlay_shader, [0.4, 0.4, 0.5, 0.5], overlay(SHADOW));
        let circle = fake.quad(render_target::WORLD, s.sprite_layer, s.overlay_shader, [0.4, 0.4, 0.5, 0.5], overlay(GREEN));
        let enemy = fake.quad(render_target::WORLD, s.sprite_layer, s.overlay_shader, [0.4, 0.4, 0.5, 0.5], overlay(RED));
        let bar = fake.quad(render_target::WORLD, s.sprite_layer, s.health_bar_shader, [0.4, 0.38, 0.5, 0.39], plain());
        let unit = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.4, 0.4, 0.5, 0.5], picture(40, GREEN));
        let text = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, text_shader, [0.4, 0.1, 0.5, 0.15], plain());
        let icon = fake.quad(render_target::SCREEN, s.console_frame_layer + 3, 0, [0.8, 0.1, 0.85, 0.2], plain());
        let chat = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, 0, [0.31, 0.28, 0.4, 0.3], plain());
        let cursor = fake.quad(render_target::SCREEN, s.cursor_layer, 0, [0.5, 0.45, 0.53, 0.5], plain());
        let world = fake.quad(render_target::SCREEN, s.world_layer, 3, WHOLE, plain());
        let chat_rect = SCREEN.of_game([190.0, 330.0, 460.0, 348.0]);
        let plan = Plan { hidden: part::CURSOR | part::SHADOWS | part::HEALTH_BARS | part::TEXT | part::CHAT_INPUT, ..Plan::default() };
        let drawn = fake.edit(&plan, &[(part::CHAT_INPUT, chat_rect)], &[]);
        let shown: Vec<bool> = [world, frame, text, icon, chat, cursor, shadow, circle, enemy, bar, unit].iter().map(|c| fake.shown(*c)).collect();
        assert_eq!(shown, [true, true, false, true, false, false, false, true, true, false, true], "{}-bit", layout.pointer_bytes * 8);
        assert!(drawn.is_some_and(|cursor| cursor.hidden), "a hidden cursor still tells where the game put it");
        assert!(fake.shown(panel) && fake.shown(time_box) && !fake.shown(time));
        fake.edit(&Plan { hidden: part::CONSOLE_FRAME | part::SELECTION_CIRCLES, ..Plan::default() }, &[], &[]);
        assert!(!fake.shown(frame) && !fake.shown(circle) && !fake.shown(enemy) && fake.shown(world) && fake.shown(icon));
        assert!(!fake.shown(panel) && !fake.shown(time_box), "the console's panels and boxes, queued with its frame before the world, go with it");
    }
}

#[test]
fn tints_multiply_the_color_each_part_draws_with() {
    for layout in layouts() {
        let mut fake = FakeQueue::new(layout);
        let s = fake.scene();
        let world = fake.quad(render_target::SCREEN, s.world_layer, 3, WHOLE, plain());
        let circle = fake.quad(render_target::WORLD, s.sprite_layer, s.overlay_shader, [0.4, 0.4, 0.5, 0.5], overlay(RED));
        let shadow = fake.quad(render_target::WORLD, s.sprite_layer, s.overlay_shader, [0.4, 0.4, 0.5, 0.5], overlay(SHADOW));
        let minimap = fake.quad(render_target::SCREEN, s.console_frame_layer + 6, 0, [0.01, 0.04, 0.2, 0.24], plain());
        let card = fake.quad(render_target::SCREEN, s.console_frame_layer + 3, 0, [0.8, 0.1, 0.85, 0.2], plain());
        let plan = Plan {
            tints: vec![(part::WORLD, [0.5, 0.5, 0.5, 1.0]), (part::SELECTION_CIRCLES, [0.0, 0.0, 1.0, 1.0]), (part::MINIMAP, [1.0, 1.0, 1.0, 0.25])],
            ..Plan::default()
        };
        fake.edit(&plan, &[(part::MINIMAP, SCREEN.of_game([0.0, 315.0, 138.0, 480.0]))], &[]);
        assert_eq!(fake.constants(world, 0), [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(fake.constants(circle, 0), [1.0; 4], "a circle's own color is in its overlay constants");
        assert_eq!(fake.constants(circle, s.overlay_color_constant), [0.0, 0.0, 0.0, 1.0], "a red circle is a circle");
        assert_eq!(fake.constants(shadow, s.overlay_color_constant), SHADOW);
        assert_eq!(fake.constants(minimap, 0), [1.0, 1.0, 1.0, 0.25]);
        assert_eq!(fake.constants(card, 0), [1.0; 4]);
    }
}

#[test]
fn the_cursor_scales_about_its_anchor_and_only_a_whole_quad_is_taken() {
    for layout in layouts() {
        let mut fake = FakeQueue::new(layout);
        let s = fake.scene();
        let cursor = fake.quad(render_target::SCREEN, s.cursor_layer, 0, [0.3125, 0.64375, 0.34375, 0.6875], plain());
        let place = fake.edit(&Plan { cursor: Some(CursorScale { scale: 2.0, anchor: [0.0, 0.0] }), ..Plan::default() }, &[], &[]).unwrap().place;
        let [left, bottom, right, top] = fake.quad_of(cursor);
        assert!((left - 0.3125).abs() < 1e-6 && (top - 0.6875).abs() < 1e-6, "the top left stays");
        assert!((right - 0.375).abs() < 1e-6 && (bottom - 0.6).abs() < 1e-6);
        assert!((place.game[0] - 200.0).abs() < 1e-3 && (place.game[1] - 150.0).abs() < 1e-3);
        assert!((place.render[2] - 480.0).abs() < 1e-2 && (place.render[3] - 384.0).abs() < 1e-2);
        assert_eq!(fake.edit(&Plan::default(), &[], &[]).map(|cursor| cursor.hidden), Some(false), "a watch alone reads the cursor");

        let mut fake = FakeQueue::new(layout);
        let strip = fake.command(render_target::SCREEN, s.cursor_layer, 0, [0.4, 0.4, 0.5, 0.5], plain(), 6);
        let scale = Plan { cursor: Some(CursorScale { scale: 3.0, anchor: [0.5, 0.5] }), ..Plan::default() };
        assert_eq!(fake.edit(&scale, &[], &[]), None, "a cursor command of other than four vertices is left alone");
        assert_eq!(fake.quad_of(strip), [0.4, 0.4, 0.5, 0.5]);
        let mut fake = FakeQueue::new(layout);
        let cut = fake.quad(render_target::SCREEN, s.cursor_layer, 0, [0.4, 0.4, 0.5, 0.5], plain());
        let mut queue = fake.queue();
        queue.vertex_bytes -= 4;
        assert_eq!(unsafe { edit(&scale, &s, &layout.render, &queue, &[], &[], &SCREEN) }, None, "nor one past the bytes the buffer holds");
        assert_eq!(fake.quad_of(cut), [0.4, 0.4, 0.5, 0.5]);
    }
}

/// The learned picture numbers are one table: the tests that use it take turns.
static LEARNING: Mutex<()> = Mutex::new(());

fn learned(pairs: &[(u32, u32)]) {
    *lock(&PICTURE_NUMBERS) = pairs.iter().map(|(image, number)| Learned::new(*image, *number)).collect();
}

#[test]
fn units_keep_their_own_pictures_and_picture_numbers_are_learned_and_unlearned() {
    let _turn = lock(&LEARNING);
    for layout in layouts() {
        learned(&[]);
        let mut fake = FakeQueue::new(layout);
        let s = fake.scene();
        let left = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.40, 0.40, 0.44, 0.45], picture(150, GREEN));
        let right = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.43, 0.40, 0.47, 0.45], picture(150, GREEN));
        let other = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.41, 0.40, 0.45, 0.45], picture(92, GREEN));
        let red = UnitTint { multiply: Some([1.0, 0.2, 0.2, 1.0]), player_color: Some([0.0, 0.0, 1.0, 1.0]) };
        let plan = Plan { units: vec![(7, red), (8, UnitTint { multiply: None, player_color: None })], ..Plan::default() };
        let images = [UnitImage { unit: 8, image: 17, at: [0.401, 0.45] }, UnitImage { unit: 7, image: 17, at: [0.429, 0.451] }];
        fake.edit(&plan, &[], &images);
        assert_eq!(fake.constants(right, 0), [1.0, 0.2, 0.2, 1.0]);
        assert_eq!(fake.constants(right, s.player_color_constant), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(fake.constants(left, 0), [1.0; 4], "the unit beside it keeps its picture");
        assert_eq!(fake.constants(other, 0), [1.0; 4]);
        assert_eq!(*lock(&PICTURE_NUMBERS), vec![Learned::new(17, 150)]);

        let mut fake = FakeQueue::new(layout);
        let decoy = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.43, 0.40, 0.47, 0.45], picture(92, GREEN));
        let own = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.44, 0.41, 0.48, 0.46], picture(150, GREEN));
        fake.edit(&plan, &[], &[UnitImage { unit: 7, image: 17, at: [0.43, 0.45] }]);
        assert_eq!(fake.constants(own, 0), [1.0, 0.2, 0.2, 1.0], "a learned number picks the farther picture of that number");
        assert_eq!(fake.constants(decoy, 0), [1.0; 4]);

        let mut fake = FakeQueue::new(layout);
        let far = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.48, 0.40, 0.52, 0.45], picture(150, GREEN));
        fake.edit(&plan, &[], &[UnitImage { unit: 7, image: 18, at: [0.43, 0.45] }]);
        assert_eq!(fake.constants(far, 0), [1.0; 4], "an image of no known number pairs only with a picture right where it is");
    }
}

#[test]
fn a_turret_over_its_body_takes_its_own_picture_by_where_its_frame_starts() {
    let _turn = lock(&LEARNING);
    for layout in layouts() {
        learned(&[]);
        let mut fake = FakeQueue::new(layout);
        let s = fake.scene();
        let body = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.7879, 0.712, 0.8371, 0.7891], picture(126, GREEN));
        let turret = fake.quad(render_target::WORLD, s.sprite_layer, s.sprite_shader, [0.7707, 0.7557, 0.8379, 0.8193], picture(172, GREEN));
        let red = UnitTint { multiply: Some([1.0, 0.2, 0.2, 1.0]), player_color: None };
        let plan = Plan { units: vec![(7, red)], ..Plan::default() };
        let images = [UnitImage { unit: 7, image: 234, at: [0.7938, 0.7979] }, UnitImage { unit: 7, image: 235, at: [0.7781, 0.8229] }];
        fake.edit(&plan, &[], &images);
        let tinted = [1.0, 0.2, 0.2, 1.0];
        assert_eq!((fake.constants(body, 0), fake.constants(turret, 0)), (tinted, tinted), "{}-bit", layout.pointer_bytes * 8);
        assert_eq!(*lock(&PICTURE_NUMBERS), vec![Learned::new(235, 172), Learned::new(234, 126)]);
    }
}

#[test]
fn an_image_learns_each_number_it_draws_with_and_drops_one_that_stops_holding() {
    let _turn = lock(&LEARNING);
    learned(&[(17, 92)]);
    let images = [UnitImage { unit: 7, image: 17, at: [0.45, 0.425] }];
    let pictures = [Picture { command: 1, number: 150, at: [0.451, 0.425], bounds: [0.44, 0.41, 0.46, 0.44], order: 0 }];
    let mut matching = Matching::new();
    let mut table = lock(&PICTURE_NUMBERS);
    assert_eq!(match_pictures(&mut matching, &pictures, &images, &mut table), [(0, 0)], "a picture right where the image is");
    let pairs: Vec<(u32, u32)> = table.iter().map(|pair| (pair.image, pair.number)).collect();
    assert_eq!(pairs, [(17, 92), (17, 150)], "a unit turned draws with another number");
    let turned = [Picture { number: 92, at: [0.47, 0.425], ..pictures[0] }];
    let farther = [UnitImage { at: [0.44, 0.425], ..images[0] }];
    assert_eq!(match_pictures(&mut matching, &turned, &farther, &mut table), [(0, 0)], "a learned number reaches farther");
    for _ in 0..MISSES_TO_FORGET {
        match_pictures(&mut matching, &pictures, &images, &mut table);
    }
    assert_eq!(*table, vec![Learned::new(17, 150)], "the pair that stopped holding is dropped");
}

#[test]
fn units_crowded_on_one_picture_all_take_it_for_shapes_but_one_for_a_tint() {
    let _turn = lock(&LEARNING);
    let mut table = vec![Learned::new(17, 150)];
    let images = [
        UnitImage { unit: 7, image: 17, at: [0.451, 0.425] },
        UnitImage { unit: 8, image: 17, at: [0.4525, 0.425] },
        UnitImage { unit: 9, image: 17, at: [0.4552, 0.425] },
    ];
    let pictures = [Picture { command: 1, number: 150, at: [0.451, 0.425], bounds: [0.44, 0.41, 0.46, 0.44], order: 4 }];
    let mut matching = Matching::new();
    assert_eq!(match_pictures(&mut matching, &pictures, &images, &mut table), [(0, 0)]);
    assert_eq!(shared_pictures(&mut matching, pictures.len(), &images), [(0, 1), (0, 2)]);
    let pictures = [pictures[0], Picture { command: 2, number: 150, at: [0.455, 0.425], ..pictures[0] }];
    assert_eq!(match_pictures(&mut matching, &pictures, &images, &mut table), [(0, 0), (1, 2)]);
    assert_eq!(shared_pictures(&mut matching, pictures.len(), &images), [(0, 1)], "a unit with a picture of its own takes no other");
}

#[test]
fn a_unit_whose_pictures_were_not_found_keeps_their_box_for_a_few_updates_moved_with_it() {
    let unit = |x: u16, picture: Option<[f32; 4]>| SeenUnit { unit: 7, x, y: 240, unit_type: 0, picture, orders: None };
    let [u, v] = SCREEN.of_map(320.0, 240.0);
    let mut kept = Vec::new();
    let mut seen = [unit(320, Some([u - 0.02, v - 0.01, u + 0.02, v + 0.03]))];
    keep_pictures(&mut seen, &mut kept, &SCREEN);
    let step = 64.0 / SCREEN.map[2];
    for _ in 0..KEEP_PICTURE {
        let mut seen = [unit(384, None)];
        keep_pictures(&mut seen, &mut kept, &SCREEN);
        let [left, bottom, right, top] = seen[0].picture.unwrap();
        assert!((left - (u + step - 0.02)).abs() < 1e-5 && (bottom - (v - 0.01)).abs() < 1e-5, "{left} {bottom}");
        assert!((right - (u + step + 0.02)).abs() < 1e-5 && (top - (v + 0.03)).abs() < 1e-5);
        assert_eq!(seen[0].orders, None);
    }
    let mut seen = [unit(384, None)];
    keep_pictures(&mut seen, &mut kept, &SCREEN);
    assert_eq!(seen[0].picture, None, "kept no longer");
    keep_pictures(&mut [], &mut kept, &SCREEN);
    assert!(kept.is_empty(), "a unit no longer seen is forgotten");
}

#[test]
fn sessions_wishes_unite_and_a_forgotten_session_leaves_nothing() {
    let _turn = lock(&WISHING);
    let (one, two) = (0x5ce_0001, 0x5ce_0002);
    tint_units(one, &[9, 9, 9], Some(UnitTint { multiply: Some([0.5; 4]), player_color: None }));
    tint_units(two, &[9], Some(UnitTint { multiply: Some([0.5; 4]), player_color: Some([1.0; 4]) }));
    hide(one, part::CURSOR);
    hide(two, part::MINIMAP);
    scale_cursor(one, Some(CursorScale { scale: 2.0, anchor: [0.0; 2] }));
    scale_cursor(two, Some(CursorScale { scale: 3.0, anchor: [0.5; 2] }));
    let plan = Plan::of(lock(&WANTS).as_ref().unwrap());
    assert_eq!(plan.hidden, part::CURSOR | part::MINIMAP);
    assert_eq!(plan.units, vec![(9, UnitTint { multiply: Some([0.25; 4]), player_color: Some([1.0; 4]) })], "a unit named twice is tinted once");
    assert_eq!(plan.cursor.map(|c| c.scale), Some(3.0));
    forget(two);
    let plan = Plan::of(lock(&WANTS).as_ref().unwrap());
    assert_eq!((plan.hidden, plan.units[0].1.multiply), (part::CURSOR, Some([0.5; 4])));
    assert_eq!(cursor_place(one), None);
    assert!(WATCHED.load(Ordering::Acquire));
    forget(one);
    assert!(lock(&PLAN).is_none() && !PLANNED.load(Ordering::Acquire) && !WATCHED.load(Ordering::Acquire));
}

#[test]
fn dialog_flags_are_taken_and_given_back_only_where_this_module_took_them() {
    const VISIBLE: u32 = 2;
    let dialogs = |minimap: u32, port: u32| {
        [
            DialogFlags { dialog: 1, part: part::MINIMAP, flags: minimap },
            DialogFlags { dialog: 2, part: part::PORTRAIT, flags: port },
            DialogFlags { dialog: 3, part: 0, flags: VISIBLE },
        ]
    };
    let (writes, taken) = dialog_writes(&dialogs(VISIBLE | 0x800, VISIBLE), &[], part::MINIMAP, VISIBLE);
    assert_eq!((writes, taken.clone()), (vec![(1, 0x800)], vec![1]));
    let (writes, still) = dialog_writes(&dialogs(0x800, VISIBLE), &taken, part::MINIMAP | part::PORTRAIT, VISIBLE);
    assert_eq!((writes, still.clone()), (vec![(2, 0)], vec![1, 2]), "a held dialog stays held without a write");
    let (writes, still) = dialog_writes(&dialogs(0x800, 0), &still, part::PORTRAIT, VISIBLE);
    assert_eq!((writes, still), (vec![(1, 0x802)], vec![2]), "the part no session hides is given its flag back");
    let (writes, still) = dialog_writes(&dialogs(0x800, 0)[..1], &[1, 2], 0, VISIBLE);
    assert_eq!((writes, still), (vec![(1, 0x802)], vec![]), "a dialog gone from the list is forgotten without a write");
    let (writes, still) = dialog_writes(&dialogs(0, 0), &[], 0, VISIBLE);
    assert!(writes.is_empty() && still.is_empty(), "a dialog the game itself keeps hidden is never shown");
}

/// A unit pool, a sprite and its images in fake memory.
struct FakeUnits {
    memory: FakeMemory,
    layout: &'static Layout,
    base: usize,
}

const POOL: usize = 0x4000_0000;
const SPRITES: usize = 0x5000_0000;
const IMAGES: usize = 0x6000_0000;

impl FakeUnits {
    fn new(layout: &'static Layout) -> Self {
        let memory = FakeMemory::new(layout);
        let cunit = &layout.cunit;
        memory.put_module(cunit.array_pointer_rva, &encode_pointer(layout, POOL + cunit.selection_ptr_adjustment));
        memory.put_module(cunit.capacity_pointer_rva, &1700u32.to_le_bytes());
        Self { memory, layout, base: POOL }
    }

    fn pointer(&self, at: usize, value: usize) {
        self.memory.put(at, &encode_pointer(self.layout, value));
    }

    /// Unit `slot` with `order` at (x, y), its sprite (number, flags, the players who see it) of images (id, flags, draw function, the x of the frame it draws less the unit's).
    fn unit(&self, slot: usize, order: u8, at: (u16, u16), (sprite, sprite_flags, seen_by): (usize, u8, u8), images: &[(u16, u16, u8, i8)]) -> usize {
        let (cunit, csprite, cimage) = (&self.layout.cunit, &self.layout.csprite, &self.layout.cimage);
        let record = self.base + (slot - 1) * cunit.record_stride;
        self.memory.put(record, &vec![0; cunit.record_stride]);
        self.memory.put(record + cunit.uniqueness_identifier_offset, &[3]);
        self.memory.put(record + cunit.owner_offset, &[0]);
        self.memory.put(record + cunit.type_offset, &41u16.to_le_bytes());
        self.memory.put(record + cunit.order_offset, &[order]);
        self.memory.put(record + cunit.position_x_offset, &at.0.to_le_bytes());
        self.memory.put(record + cunit.position_y_offset, &at.1.to_le_bytes());
        let sprite_at = SPRITES + sprite * 0x100;
        self.pointer(record + cunit.sprite_ptr_offset, sprite_at);
        self.memory.put(sprite_at, &[0; 0x100]);
        self.memory.put(sprite_at + csprite.flags_offset, &[sprite_flags]);
        self.memory.put(sprite_at + csprite.visibility_flags_offset, &[seen_by]);
        for (n, &(id, flags, function, dx)) in images.iter().enumerate() {
            let image = IMAGES + (sprite * 8 + n) * 0x100;
            self.memory.put(image, &[0; 0x100]);
            self.memory.put(image + cimage.image_id_offset, &id.to_le_bytes());
            self.memory.put(image + cimage.flags_offset, &flags.to_le_bytes());
            self.memory.put(image + cimage.draw_function_offset, &[function]);
            self.memory.put(image + cimage.map_x_offset, &at.0.wrapping_add_signed(i16::from(dx)).to_le_bytes());
            self.memory.put(image + cimage.map_y_offset, &at.1.to_le_bytes());
            let next = if n + 1 < images.len() { image + 0x100 } else { 0 };
            self.pointer(image + cimage.next_offset, next);
            if n == 0 {
                self.pointer(sprite_at + csprite.first_image_ptr_offset, image);
                self.pointer(sprite_at + csprite.main_image_ptr_offset, image);
            }
        }
        record
    }

    fn images(&self, units: &[u64], viewer: u16) -> Vec<(u64, u32)> {
        let scene = self.layout.render.scene.unwrap();
        unit_images(&self.memory, self.layout, &scene, units, &SCREEN, viewer).iter().map(|image| (image.unit, image.image)).collect()
    }
}

fn id(slot: u64) -> u64 {
    slot | 3 << 16
}

#[test]
fn only_the_images_the_game_draws_for_the_player_are_a_units() {
    bwrapi_engine::fake::each_layout(|layout| {
        let fake = FakeUnits::new(layout);
        let scene = layout.render.scene.unwrap();
        fake.unit(1, 3, (100, 100), (1, 0, 1), &[(17, 0, 0, 0), (18, 0, 10, 0), (19, scene.image_hidden_flag, 0, 0), (20, 0, 0, 4)]);
        fake.unit(2, 0, (120, 100), (2, 0, 1), &[(17, 0, 0, 0)]);
        fake.unit(3, 3, (140, 100), (3, scene.sprite_hidden_flag, 1), &[(17, 0, 0, 0)]);
        fake.unit(4, 3, (160, 100), (4, 0, 2), &[(17, 0, 0, 0)]);
        assert_eq!(fake.images(&[id(1)], 0b1), [(id(1), 17), (id(1), 20)], "neither the shadow nor the hidden image");
        assert!(fake.images(&[id(2)], 0b1).is_empty(), "a dying unit");
        assert!(fake.images(&[id(3)], 0b1).is_empty(), "a carried unit, whose sprite the game hides");
        assert!(fake.images(&[id(4)], 0b1).is_empty(), "a unit the player does not see");
        assert_eq!(fake.images(&[id(4)], 0xff), [(id(4), 17)], "a replay viewer of every player sees it");
        assert!(fake.images(&[4 | 9 << 16], 0b10).is_empty(), "another unit of the slot");
        let at = unit_images(&fake.memory, layout, &scene, &[id(1)], &SCREEN, 0xff);
        assert_eq!(at[1].at, [104.0 / 640.0, 1.0 - 100.0 / 480.0], "an image lies where the frame it draws starts");

        let tank = fake.unit(5, 3, (200, 100), (5, 0, 1), &[(250, 0, 0, 0)]);
        let turret = fake.unit(6, 3, (200, 100), (6, 0, 1), &[(251, 0, 0, 0)]);
        fake.pointer(tank + layout.cunit.sub_unit_ptr_offset, turret + layout.cunit.selection_ptr_adjustment);
        assert_eq!(fake.images(&[id(5)], 0b1), [(id(5), 250), (id(5), 251)], "a turret is tinted with its unit");

        let cloaked = fake.unit(7, 3, (220, 100), (7, 0, 0b11), &[(17, 0, 0, 0)]);
        let status = bwrapi_layout::unit_status::CUNIT_STATUS_REQUIRES_DETECTION;
        fake.memory.put(cloaked + layout.cunit.status_flags_offset, &status.to_le_bytes());
        fake.memory.put(cloaked + layout.cunit.detection_player_flags_offset, &0b10u32.to_le_bytes());
        assert_eq!(fake.images(&[id(7)], 0b1), [(id(7), 17)], "the player's own cloaked or burrowed unit");
        fake.memory.put(cloaked + layout.cunit.owner_offset, &[2]);
        assert!(fake.images(&[id(7)], 0b1).is_empty(), "an enemy cloaked unit the player does not detect");
        assert_eq!(fake.images(&[id(7)], 0b10), [(id(7), 17)], "detected");
        assert_eq!(fake.images(&[id(7)], 0b101), [(id(7), 17)], "a unit of a player who shares its vision");
        assert!(fake.images(&[id(7)], 0b1000).is_empty(), "a replay showing a player who neither sees nor detects it");
        assert!(seen_units(&fake.memory, layout, &scene, &[id(7)], 0b1).is_empty(), "nor is a shape placed on it");
    });
}

#[test]
fn a_units_pictures_give_it_their_box_and_their_first_and_last_order() {
    let unit = |unit: u64| SeenUnit { unit, x: 0, y: 0, unit_type: 0, picture: None, orders: None };
    let mut seen = [unit(3), unit(7)];
    pictured(&mut seen, &[(7, [0.4, 0.4, 0.5, 0.5], 12), (9, [0.0; 4], 1), (7, [0.45, 0.3, 0.6, 0.45], 10)]);
    assert_eq!(seen[0], unit(3));
    assert_eq!((seen[1].picture, seen[1].orders), (Some([0.4, 0.3, 0.6, 0.5]), Some((10, 12))));
}

/// The minimap's commands as the game queues them: the map's edge line, its black ground on a lower layer, terrain, fog, dots, a ping, an attack alert
/// and the screen's outline, with a console command after them.
fn minimap_queue(layout: &'static Layout) -> (FakeQueue, [usize; 9]) {
    let mut fake = FakeQueue::new(layout);
    let s = fake.scene();
    let area = [0.01, 0.04, 0.21, 0.24];
    let mut colored = plain();
    colored[4..8].fill(1.0);
    let edge = fake.command(render_target::SCREEN, s.minimap_layer, 2, area, colored, 2);
    let mut black = plain();
    black[..3].fill(0.0);
    let ground = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, layout.render.color_shader, area, black);
    let terrain = fake.quad(render_target::SCREEN, s.minimap_layer, 0, area, plain());
    let fog = fake.quad(render_target::SCREEN, s.minimap_layer, s.minimap_fog_shader, WHOLE, plain());
    let dots = fake.quad(render_target::SCREEN, s.minimap_layer, 0, area, plain());
    let mut ping = plain();
    ping[..4].copy_from_slice(&GREEN);
    let ping = fake.quad(render_target::SCREEN, s.minimap_layer, 0, [0.05, 0.1, 0.1, 0.15], ping);
    let mut alert = plain();
    alert[..4].copy_from_slice(&RED);
    let alert = fake.quad(render_target::SCREEN, s.minimap_layer, 0, [0.1, 0.1, 0.15, 0.15], alert);
    let view = fake.command(render_target::SCREEN, s.minimap_layer, 2, [0.1, 0.1, 0.14, 0.13], colored, 10);
    let console = fake.quad(render_target::SCREEN, s.console_frame_layer + 2, 0, area, plain());
    for command in [terrain, fog, dots, ping, alert, console] {
        unsafe { crate::slots::write_word(command + layout.render.command.textures, 0x1000, layout.pointer_bytes) };
    }
    (fake, [edge, ground, terrain, fog, dots, ping, alert, view, console])
}

#[test]
fn each_minimap_part_drops_only_its_own_commands() {
    let cases = [
        (part::MINIMAP_TERRAIN, [true, true, true, false, false, false, false, false, false]),
        (part::MINIMAP_FOG, [false, false, false, true, false, false, false, false, false]),
        (part::MINIMAP_UNITS, [false, false, false, false, true, false, false, false, false]),
        (part::MINIMAP_ALERTS, [false, false, false, false, false, true, true, false, false]),
        (part::MINIMAP_VIEW, [false, false, false, false, false, false, false, true, false]),
    ];
    for layout in layouts() {
        for (bit, dropped) in cases {
            let (fake, commands) = minimap_queue(layout);
            fake.edit(&Plan { hidden: bit, ..Plan::default() }, &[], &[]);
            let shown: Vec<bool> = commands.iter().map(|command| fake.shown(*command)).collect();
            assert_eq!(shown, dropped.map(|dropped| !dropped), "part {bit:#x}");
        }
    }
}

#[test]
fn a_minimap_tint_reaches_the_color_each_command_draws_in() {
    let half = [0.5, 0.5, 0.5, 1.0];
    for layout in layouts() {
        let (fake, [edge, _, terrain, _, dots, ping, _, view, _]) = minimap_queue(layout);
        let plan = Plan { tints: vec![(part::MINIMAP_UNITS, half), (part::MINIMAP_ALERTS, half), (part::MINIMAP_VIEW, RED)], ..Plan::default() };
        fake.edit(&plan, &[], &[]);
        assert_eq!(fake.constants(dots, 0), half);
        assert_eq!(fake.constants(dots, 4), [0.0; 4]);
        assert_eq!(fake.constants(ping, 0), [GREEN[0] * 0.5, GREEN[1] * 0.5, GREEN[2] * 0.5, 1.0]);
        assert_eq!(fake.constants(view, 0), RED);
        assert_eq!(fake.constants(view, 4), RED);
        assert_eq!(fake.constants(terrain, 0), [1.0; 4]);
        assert_eq!(fake.constants(edge, 4), [1.0; 4]);
    }
}
