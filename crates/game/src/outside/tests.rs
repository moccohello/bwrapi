//! A session of this process talks to the block this process serves, as one of another process would.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use bwrapi_client::{Overlay, OverlayError};
use bwrapi_protocol::draw::shape_kind;
use bwrapi_protocol::input::{input_button, input_kind, InputEvent};
use bwrapi_protocol::overlay::{padded, Capture, FilterEntry, FontEntry, ListHead, TargetKey};
use bwrapi_protocol::owner::{claim, this_process};
use bwrapi_protocol::scene::{self as part, CursorPlace};

use super::*;

/// The list buffer the ABI's draw call writes, for lists of this build's shapes.
fn list_bytes(shapes: &[DrawShape], text: &[u8]) -> Vec<u8> {
    let head = ListHead {
        count: shapes.len() as u32,
        shape_size: size_of::<DrawShape>() as u32,
        text_bytes: text.len() as u32,
        resolution: 1,
        ..ListHead::default()
    };
    let mut out = vec![0u8; size_of::<ListHead>()];
    unsafe { std::ptr::copy_nonoverlapping((&head as *const ListHead).cast::<u8>(), out.as_mut_ptr(), size_of::<ListHead>()) };
    let shape_bytes = unsafe { std::slice::from_raw_parts(shapes.as_ptr().cast::<u8>(), std::mem::size_of_val(shapes)) };
    out.extend_from_slice(shape_bytes);
    out.resize(padded(out.len()), 0);
    out.extend_from_slice(text);
    out
}

fn read_list(bytes: &[u8]) -> Option<ListParts<'_>> {
    let head = unsafe { bytes.get(..size_of::<ListHead>())?.as_ptr().cast::<ListHead>().read_unaligned() };
    let shapes_at = size_of::<ListHead>();
    let shapes_end = shapes_at + head.count as usize * size_of::<DrawShape>();
    let text_at = padded(shapes_end);
    let shapes = bytes.get(shapes_at..shapes_end)?;
    let shapes = (0..head.count as usize).map(|index| unsafe { shapes.as_ptr().cast::<DrawShape>().add(index).read_unaligned() }).collect::<Vec<_>>();
    Some(ListParts {
        shapes: Cow::Owned(shapes),
        text: bytes.get(text_at..text_at + head.text_bytes as usize)?,
        pixels: &[],
        palette: false,
        sharp: head.resolution == 1,
        text_colors: head.text_colors,
    })
}

fn boxes(count: usize, marker: u32) -> Vec<DrawShape> {
    (0..count)
        .map(|index| DrawShape {
            kind: shape_kind::BOX,
            coordinates: 1,
            x1: index as i32,
            x2: index as i32 + 5,
            y2: 5,
            color: marker,
            ..DrawShape::default()
        })
        .collect()
}

fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{what} did not come");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The owner and shape count of the list whose shapes carry `marker`.
fn listed(marker: u32) -> Option<(usize, usize)> {
    draw::lists_now()
        .into_iter()
        .find(|(_, shapes, _)| shapes.first().is_some_and(|shape| shape.color == marker))
        .map(|(owner, shapes, _)| (owner, shapes.len()))
}

fn draw_list(overlay: &mut Overlay, shapes: &[DrawShape], text: &[u8]) {
    let bytes = list_bytes(shapes, text);
    overlay.draw(bytes.len(), |out| out.copy_from_slice(&bytes)).unwrap();
}

fn serving() {
    read_lists_with(read_list);
    assert!(start());
}

const PARENT: &str = "BWRAPI_TEST_OVERLAY_PARENT";
const CHILD_MARKER: u32 = 0x5eed_0001;
const CHILD_UNIT: u64 = 0x0005_0004;

/// The holder that dies: draws on the parent's block and waits to be killed.
#[test]
#[ignore = "run as a child process by sessions_of_other_processes_draw_take_input_and_are_taken_out_when_they_end"]
fn holder_child() {
    let Some(parent) = std::env::var(PARENT).ok().and_then(|pid| pid.parse().ok()) else { return };
    let mut overlay = Overlay::open(parent).unwrap();
    draw_list(&mut overlay, &boxes(3, CHILD_MARKER), b"");
    overlay.hide(bwrapi_protocol::draw::HIDDEN_WORLD | part::MINIMAP).unwrap();
    overlay.tint_units(&[CHILD_UNIT], Some((Some([0.0, 1.0, 0.0, 1.0]), None))).unwrap();
    println!("held");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// One test: the block is the process's own.
#[test]
fn sessions_of_other_processes_draw_take_input_and_are_taken_out_when_they_end() {
    serving();
    let pid = std::process::id();

    let mut first = Overlay::open(pid).unwrap();
    draw_list(&mut first, &boxes(3, 0xa1), b"");
    let (owner, count) = until("the first list", || listed(0xa1));
    assert_eq!(count, 3);
    draw_list(&mut first, &boxes(7, 0xa2), b"abc");
    until("the whole new list", || listed(0xa2).filter(|listed| listed.1 == 7));
    assert_eq!(listed(0xa1), None);
    assert_eq!(listed(0xa2).unwrap().0, owner);

    let mut second = Overlay::open(pid).unwrap();
    draw_list(&mut second, &boxes(2, 0xb1), b"");
    let (other, _) = until("the second list", || listed(0xb1));
    assert_ne!(other, owner);
    let order: Vec<usize> = draw::lists_now().into_iter().map(|(owner, _, _)| owner).filter(|known| [owner, other].contains(known)).collect();
    assert_eq!(order, [owner, other], "the lists stand in the order the sessions first drew");

    first.font(3, Some(FontEntry { number: 3, size: 20.0, weight: 400, italic: false, name: "Arial".to_owned() })).unwrap();
    until("the font", || crate::font::spec(owner, 3));
    first.hide(bwrapi_protocol::draw::HIDDEN_HUD).unwrap();
    until("the hidden parts", || (draw::hidden_now() & bwrapi_protocol::draw::HIDDEN_HUD != 0).then_some(()));
    first.filter(Some(FilterEntry { kind: 1, strength: 0.25, params: [1.0, 0.0, 0.0, 1.0] })).unwrap();
    until("the filter", || draw::current_filter().filter(|filter| filter.strength == 0.25));
    first.font(3, None).unwrap();
    until("the font's removal", || crate::font::spec(owner, 3).is_none().then_some(()));

    let (width, height) = (3840u32, 2160u32);
    let pixels = vec![0x7fu8; (width * height * 4) as usize];
    let sent = Instant::now();
    first.image_pixels(9, width, height, &pixels, 0).unwrap();
    let state = until("the image", || Some(first.image_state(9)).filter(|state| *state != image_state::PENDING));
    println!("4K image: handed over and drawable after {:?}", sent.elapsed());
    assert_eq!(state, image_state::READY);
    assert_eq!(draw::image_state(owner, 9), image_state::READY);
    assert_eq!(first.image_state(10), image_state::NONE);
    first.image_remove(9).unwrap();
    until("the image's removal", || (draw::image_state(owner, 9) == image_state::NONE).then_some(()));

    let far = Capture { flags: 0, resolution: 0, rects: vec![[10_000, 10_000, 10_100, 10_100]] };
    first.capture(far).unwrap();
    let queue = until("the queue", || queue::of(owner));
    let at = |kind, x, y| InputEvent { kind, button: input_button::LEFT, x, y, ..InputEvent::default() };
    assert!(!queue.take(&at(input_kind::MOUSE_MOVE, 5, 5)));
    assert!(queue.take(&at(input_kind::MOUSE_DOWN, 10_050, 10_050)));
    assert!(queue.take(&at(input_kind::MOUSE_MOVE, 5, 5)));
    assert!(queue.take(&at(input_kind::MOUSE_UP, 5, 5)));
    assert!(!queue.take(&at(input_kind::MOUSE_MOVE, 6, 6)));
    let mut events = [InputEvent::default(); 16];
    assert_eq!(first.poll(&mut events), (3, 0));
    assert_eq!(
        events[..3].iter().map(|event| event.kind).collect::<Vec<_>>(),
        [input_kind::MOUSE_DOWN, input_kind::MOUSE_MOVE, input_kind::MOUSE_UP]
    );
    for _ in 0..bwrapi_protocol::overlay::EVENTS + 5 {
        queue.take(&at(input_kind::MOUSE_MOVE, 10_001, 10_001));
    }
    let (count, lost) = first.poll(&mut events);
    assert_eq!((count, lost), (16, 5));
    first.capture(Capture::default()).unwrap();
    until("the queue's end", || queue::of(owner).is_none().then_some(()));

    drop(first);
    until("the closed session's list to go", || listed(0xa2).is_none().then_some(()));
    until("its parts to show", || (draw::hidden_now() & bwrapi_protocol::draw::HIDDEN_HUD == 0).then_some(()));
    until("its filter to go", || draw::current_filter().is_none_or(|filter| filter.strength != 0.25).then_some(()));
    assert!(listed(0xb1).is_some());

    scene_wishes_go_over_and_leave_with_their_session(pid);
    a_holder_the_dll_cannot_reach_keeps_its_place_until_it_closes();
    watching_another_target_keeps_the_watches_before_it(pid);

    let mut thousand = boxes(1000, 0xc0);
    let key = Box::new(0u64);
    let timed = std::ptr::addr_of!(*key) as usize;
    let rounds = 300;
    let (mut publish, mut read) = (Duration::ZERO, Duration::ZERO);
    for round in 0..rounds {
        thousand[0].x2 = round + 10;
        let bytes = list_bytes(&thousand, b"");
        let started = Instant::now();
        second.draw(bytes.len(), |out| out.copy_from_slice(&bytes)).unwrap();
        publish += started.elapsed();
        let started = Instant::now();
        let parts = read_list(&bytes).unwrap();
        draw::set(timed, &parts.shapes, parts.text, parts.pixels, false, true, &parts.text_colors).unwrap();
        read += started.elapsed();
    }
    draw::remove(timed);
    until("the last of the thousand", || {
        draw::lists_now().into_iter().find(|(known, shapes, _)| *known == other && shapes.len() == 1000 && shapes[0].x2 == rounds + 9)
    });
    println!("1000 shapes: hand over {:?}, read and set {:?} a list", publish / rounds as u32, read / rounds as u32);

    assert_eq!(Overlay::open(0).err(), Some(OverlayError::NoDll));
    let held: Vec<Overlay> = (0..SESSIONS).map_while(|_| Overlay::open(pid).ok()).collect();
    assert_eq!(held.len(), SESSIONS - 1);
    assert_eq!(Overlay::open(pid).err(), Some(OverlayError::Full));
    drop(held);
    drop(second);
    until("the second list to go", || listed(0xc0).is_none().then_some(()));
    let mut overlay = until("a free place", || Overlay::open(pid).ok());
    waits_for_screen_updates(&mut overlay);
}

/// The wishes of the game's own screen parts go over as tables into the scene's plan, and leave it when the session closes
/// or its process ends; the cursor comes back through the block.
fn scene_wishes_go_over_and_leave_with_their_session(pid: u32) {
    let _turn = crate::lock(&scene::WISHING);
    let shared = SHARED.get().expect("served");
    shared.block.screen_parts.store(1, Relaxed);
    let mut overlay = Overlay::open(pid).unwrap();
    assert!(overlay.screen_parts());
    let half = [0.5, 0.5, 0.5, 1.0];
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    overlay.hide(part::HUD | part::MINIMAP | part::CURSOR).unwrap();
    overlay.tint_ui(part::SHADOWS | part::TEXT, half).unwrap();
    overlay.tint_units(&[0x1_0001, 0x2_0002, 0x3_0003], Some((Some(red), None))).unwrap();
    overlay.tint_units(&[0x3_0003], Some((None, Some(blue)))).unwrap();
    overlay.cursor_scale(Some((2.0, [0.5, 0.5]))).unwrap();
    overlay.world_share(Some(1.0)).unwrap();
    until("the world share", || (crate::world_share::wanted() == Some(1.0)).then_some(()));
    let plan = until("the scene's plan", || scene::plan_now().filter(|plan| plan.cursor.is_some()));
    assert_eq!(plan.hidden, part::MINIMAP | part::CURSOR, "the parts past the HUD go to the scene");
    assert_eq!(draw::hidden_now() & part::HUD, part::HUD, "the HUD goes to the draw module");
    assert_eq!(plan.tints, vec![(part::SHADOWS, half), (part::TEXT, half)]);
    let tint = |multiply, player_color| UnitTint { multiply, player_color };
    assert_eq!(plan.units, vec![(0x1_0001, tint(Some(red), None)), (0x2_0002, tint(Some(red), None)), (0x3_0003, tint(None, Some(blue)))]);
    assert_eq!(plan.cursor.map(|cursor| (cursor.scale, cursor.anchor)), Some((2.0, [0.5, 0.5])));

    overlay.tint_ui(part::TEXT, [1.0; 4]).unwrap();
    overlay.tint_units(&[0x1_0001], None).unwrap();
    overlay.cursor_scale(None).unwrap();
    let plan = until("the changed plan", || scene::plan_now().filter(|plan| plan.cursor.is_none()));
    assert_eq!((plan.tints.len(), plan.units.len()), (1, 2));

    assert_eq!(overlay.cursor().ok(), Some(None), "the watch starts with the first read");
    until("the watch", || (shared.cursor_watchers.load(Relaxed) == 1).then_some(()));
    let place = CursorPlace { render: [10.0, 20.0, 42.0, 52.0], game: [5.0, 10.0, 21.0, 26.0] };
    scene::set_last_cursor(Some(scene::Cursor { place, hidden: true }));
    rendered();
    let copy = overlay.cursor().unwrap().expect("the cursor of the update after the watch");
    assert!(copy.drawn && copy.hidden);
    assert_eq!(copy.place, place);
    scene::set_last_cursor(None);
    rendered();
    assert!(!overlay.cursor().unwrap().unwrap().drawn, "an update without a cursor");

    drop(overlay);
    until("the closed session's wishes to go", || scene::plan_now().is_none().then_some(()));
    until("its watch to end", || (shared.cursor_watchers.load(Relaxed) == 0).then_some(()));
    until("its world share to go", || crate::world_share::wanted().is_none().then_some(()));
    assert_eq!(draw::hidden_now() & part::HUD, 0);

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "outside::tests::holder_child", "--ignored", "--nocapture", "--test-threads=1"])
        .env(PARENT, pid.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|line| line.is_ok_and(|line| line.contains("held"))));
    until("the child's list", || listed(CHILD_MARKER));
    let plan = until("the child's wishes", || scene::plan_now().filter(|plan| plan.units.len() == 1));
    assert_eq!((plan.hidden, plan.units[0].0), (part::MINIMAP, CHILD_UNIT));
    child.kill().unwrap();
    child.wait().unwrap();
    until("the dead child's list to go", || listed(CHILD_MARKER).is_none().then_some(()));
    until("its hidden world to show", || (draw::hidden_now() & bwrapi_protocol::draw::HIDDEN_WORLD == 0).then_some(()));

    until("its wishes to go", || scene::plan_now().is_none().then_some(()));
    shared.block.screen_parts.store(0, Relaxed);
}
fn wake(shared: &Shared) {
    unsafe { SetEvent(shared.wake) };
}

/// A place whose session names objects the DLL cannot open tells so and stays held; a place closed before the DLL looked
/// is freed without an answer.
fn a_holder_the_dll_cannot_reach_keeps_its_place_until_it_closes() {
    let shared = SHARED.get().expect("served");
    let owner = this_process();
    let take = || {
        let index = claim(shared.block.places.iter().map(|place| &place.owner), owner).expect("a free place");
        let place = &shared.block.places[index];
        place.reset();
        place
    };
    let place = take();
    place.session.store(0x7fff_0001, Release);
    wake(shared);
    until("the refusal", || (place.answer.load(Acquire) == answer::UNREACHABLE).then_some(()));
    wake(shared);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(place.owner.load(Acquire), owner, "the place stays its holder's");
    place.closed.store(1, Release);
    wake(shared);
    until("the closed place to be free", || (place.owner.load(Acquire) != owner).then_some(()));

    let place = take();
    place.closed.store(1, Release);
    place.session.store(0x7fff_0002, Release);
    wake(shared);
    until("the place closed before a look to be free", || (place.owner.load(Acquire) != owner).then_some(()));
    assert_eq!(place.answer.load(Acquire), answer::PENDING);
}

/// A session that starts watching another target reads the targets it watched before as it did.
fn watching_another_target_keeps_the_watches_before_it(pid: u32) {
    let shared = SHARED.get().expect("served");
    let mut overlay = Overlay::open(pid).unwrap();
    let first = TargetKey { kind: 1, target_box: 0, id: 0x0001_0007, name: String::new() };
    let second = TargetKey { kind: 3, target_box: 0, id: 1, name: "Minimap".to_owned() };
    assert_eq!(overlay.target(&first).unwrap(), None, "a watch starts with the first read");
    rendered();
    let place = CursorPlace { render: [1.0, 2.0, 3.0, 4.0], game: [0.5, 1.0, 1.5, 2.0] };
    for slots in &shared.block.targets {
        slots[0].write(&TargetCopy { shown: true, key: first.tag(), place, written: renders() });
    }
    assert_eq!(overlay.target(&first).unwrap(), Some(Some(place)));
    assert_eq!(overlay.target(&second).unwrap(), None);
    assert_eq!(overlay.target(&first).unwrap(), Some(Some(place)), "the first watch goes on");
    for slots in &shared.block.targets {
        slots[0].write(&TargetCopy { shown: true, key: second.tag(), place, written: renders() });
    }
    assert_eq!(overlay.target(&first).unwrap(), None, "a rectangle of another target is not the first's");
}

fn waits_for_screen_updates(overlay: &mut Overlay) {
    assert_eq!(overlay.wait_render(Duration::from_millis(20)), None);
    let renderer = std::thread::spawn(|| {
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(10));
            rendered();
        }
    });
    let first = overlay.wait_render(Duration::from_secs(5)).expect("a render");
    renderer.join().unwrap();
    let last = overlay.wait_render(Duration::from_millis(1)).unwrap_or(first);
    assert!(last >= first && last <= renders());
    let seen = renders();
    let waiter = std::thread::spawn(move || wait_render(seen, Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(20));
    rendered();
    assert_eq!(waiter.join().unwrap(), Some(seen + 1));
    let started = Instant::now();
    for _ in 0..10_000 {
        rendered();
    }
    println!("a screen update's cost of the sessions outside, one of them waiting: {:?}", started.elapsed() / 10_000);
}
