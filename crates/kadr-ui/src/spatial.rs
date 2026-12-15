//! Directional focus shared by the shell and settings windows.

use std::{any::Any, cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    App, Bounds, Div, Edges, Element, ElementId, FocusHandle, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, ListState, Overflow, Pixels, Point, Position, ScrollHandle,
    SharedString, Stateful, Style, Window, actions, outline, prelude::*, px, rgb,
};

actions!(
    kadr_spatial,
    [MoveUp, MoveDown, MoveLeft, MoveRight, Select]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    fn vertical(self) -> bool {
        matches!(self, Self::Up | Self::Down)
    }

    fn forward(self) -> bool {
        matches!(self, Self::Down | Self::Right)
    }
}

type Activate = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
struct Target {
    key: ElementId,
    scope: SharedString,
    focus: FocusHandle,
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    scroll: Vec<ScrollRegion>,
    remote: bool,
    activate: Activate,
    payload: Option<Rc<dyn Any>>,
}

impl Target {
    fn visible(&self) -> Bounds<Pixels> {
        self.bounds.intersect(&self.clip)
    }

    fn geometry(&self) -> Bounds<Pixels> {
        let visible = self.visible();
        if visible.is_empty() {
            self.bounds
        } else {
            visible
        }
    }

    fn eligible(&self, scope: &SharedString, remote: bool) -> bool {
        self.scope == *scope && (!remote || self.remote)
    }
}

#[derive(Clone)]
enum ScrollRegion {
    View {
        handle: ScrollHandle,
        axis: Point<bool>,
    },
    Row {
        group: &'static str,
        state: ListState,
        index: usize,
    },
}

#[derive(Clone)]
struct Location {
    key: ElementId,
    remote: bool,
}

struct Pending {
    scope: SharedString,
    origin: Target,
    direction: Direction,
    remote: bool,
    group: &'static str,
    row: usize,
}

#[derive(Default)]
struct State {
    frame: u64,
    base: SharedString,
    scope: SharedString,
    painting_scope: Option<SharedString>,
    painting_frame: bool,
    painting_scroll: Vec<ScrollRegion>,
    handles: HashMap<ElementId, (FocusHandle, u64)>,
    targets: Vec<Target>,
    locations: HashMap<SharedString, Location>,
    active: bool,
    restore: bool,
    pending: Option<Pending>,
    scheduled: bool,
}

/// One instance per window. Register controls during render and call `begin_frame`
/// once from the root before rendering them. Scope and scroll wrappers preserve layout.
#[derive(Clone, Default)]
pub struct SpatialFocus(Rc<RefCell<State>>);

impl SpatialFocus {
    pub fn begin_frame(&self, base: impl Into<SharedString>) {
        let mut state = self.0.borrow_mut();
        let base = base.into();
        state.frame += 1;
        let frame = state.frame;
        state.handles.retain(|_, (_, seen)| frame - *seen <= 2);
        state.targets.clear();
        state.scheduled = false;
        if state.frame == 1 || state.base != base {
            state.base = base.clone();
            state.set_scope(base);
        }
    }

    /// Use a distinct active scope for each modal or dropdown. Re-entering a
    /// scope restores its previously selected control when it is still visible.
    pub fn set_scope(&self, scope: impl Into<SharedString>) {
        self.0.borrow_mut().set_scope(scope.into());
    }

    pub fn is_active(&self) -> bool {
        self.0.borrow().active
    }

    pub(crate) fn remote_focus_on(&self, card: &ElementId, menu: &ElementId) -> bool {
        let state = self.0.borrow();
        state.active
            && state.locations.get(&state.scope).is_some_and(|location| {
                location.remote && (&location.key == card || &location.key == menu)
            })
    }

    pub(crate) fn is_visible(&self, focus: &FocusHandle) -> bool {
        self.0
            .borrow()
            .targets
            .iter()
            .any(|target| target.focus == *focus && !target.visible().is_empty())
    }

    pub(crate) fn activate(&self, window: &mut Window) {
        if !std::mem::replace(&mut self.0.borrow_mut().active, true) {
            window.refresh();
        }
    }

    pub fn clear(&self, window: &mut Window) {
        let mut state = self.0.borrow_mut();
        state.pending = None;
        if std::mem::take(&mut state.active) {
            window.refresh();
        }
    }

    /// Register the actual control. Use a stable key unique within the window,
    /// and keep the normal click listener on the button.
    pub fn target(
        &self,
        button: Stateful<Div>,
        key: impl Into<ElementId>,
        remote_allowed: bool,
        activate: impl Fn(&mut Window, &mut App) + 'static,
        cx: &mut App,
    ) -> Stateful<Div> {
        let key = key.into();
        let focus = self.handle(key.clone(), cx);
        self.target_with_focus(button, key, &focus, remote_allowed, activate)
    }

    fn handle(&self, key: ElementId, cx: &App) -> FocusHandle {
        {
            let mut state = self.0.borrow_mut();
            let frame = state.frame;
            let (handle, seen) = state
                .handles
                .entry(key)
                .or_insert_with(|| (cx.focus_handle().tab_index(0).tab_stop(true), frame));
            *seen = frame;
            handle.clone()
        }
    }

    /// Register a typed action payload for synchronous Select on a leased view.
    /// `activate` remains the callback for callers using ordinary `select`.
    pub fn target_payload(
        &self,
        button: Stateful<Div>,
        key: impl Into<ElementId>,
        remote_allowed: bool,
        activate: impl Fn(&mut Window, &mut App) + 'static,
        payload: Rc<dyn Any>,
        cx: &App,
    ) -> Stateful<Div> {
        let key = key.into();
        let focus = self.handle(key.clone(), cx);
        self.mark(
            button.track_focus(&focus),
            key,
            &focus,
            remote_allowed,
            Rc::new(activate),
            Some(payload),
        )
    }

    pub fn target_with_focus_payload(
        &self,
        button: Stateful<Div>,
        key: impl Into<ElementId>,
        focus: &FocusHandle,
        remote_allowed: bool,
        activate: impl Fn(&mut Window, &mut App) + 'static,
        payload: Rc<dyn Any>,
    ) -> Stateful<Div> {
        self.mark(
            button.track_focus(focus),
            key.into(),
            focus,
            remote_allowed,
            Rc::new(activate),
            Some(payload),
        )
    }

    pub fn target_with_focus(
        &self,
        button: Stateful<Div>,
        key: impl Into<ElementId>,
        focus: &FocusHandle,
        remote_allowed: bool,
        activate: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        self.observe_focus(
            button.track_focus(focus),
            key,
            focus,
            remote_allowed,
            activate,
        )
    }

    /// Register the rectangle of a nested control that already tracks this handle.
    pub fn observe_focus(
        &self,
        container: Stateful<Div>,
        key: impl Into<ElementId>,
        focus: &FocusHandle,
        remote_allowed: bool,
        activate: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        self.mark(
            container,
            key.into(),
            focus,
            remote_allowed,
            Rc::new(activate),
            None,
        )
    }

    fn mark(
        &self,
        container: Stateful<Div>,
        key: ElementId,
        focus: &FocusHandle,
        remote: bool,
        activate: Activate,
        payload: Option<Rc<dyn Any>>,
    ) -> Stateful<Div> {
        container.child(Marker {
            navigation: self.clone(),
            key,
            focus: focus.clone(),
            remote,
            activate,
            payload,
        })
    }

    /// Draw the active target's ring after the contents of this surface.
    /// A target outside a frame draws its ring at its own position in paint order.
    pub fn frame<E: IntoElement>(&self, child: E) -> impl IntoElement + 'static {
        self.wrap(child, ContainerKind::Frame)
    }

    pub fn scoped<E: IntoElement>(
        &self,
        scope: impl Into<SharedString>,
        child: E,
    ) -> impl IntoElement + 'static {
        self.wrap(child, ContainerKind::Scope(scope.into()))
    }

    pub fn scroll(
        &self,
        mut child: Stateful<Div>,
        handle: &ScrollHandle,
    ) -> impl IntoElement + Styled + use<> {
        let overflow = &child.interactivity().base_style.overflow;
        let axis = Point::new(
            overflow.x == Some(Overflow::Scroll),
            overflow.y == Some(Overflow::Scroll),
        );
        self.wrap(
            child.track_scroll(handle),
            ContainerKind::Scroll(ScrollRegion::View {
                handle: handle.clone(),
                axis,
            }),
        )
    }

    pub(crate) fn virtual_row<E: IntoElement>(
        &self,
        group: &'static str,
        state: &ListState,
        index: usize,
        child: E,
    ) -> impl IntoElement + 'static {
        self.wrap(
            child,
            ContainerKind::Scroll(ScrollRegion::Row {
                group,
                state: state.clone(),
                index,
            }),
        )
    }

    fn wrap<E: IntoElement>(&self, child: E, kind: ContainerKind) -> Container<E::Element> {
        Container {
            navigation: self.clone(),
            child: child.into_element(),
            kind,
        }
    }

    pub fn navigate(&self, direction: Direction, window: &mut Window, cx: &mut App) -> bool {
        self.navigate_from(direction, false, window, cx)
    }

    pub fn navigate_from(
        &self,
        direction: Direction,
        remote: bool,
        window: &mut Window,
        _cx: &mut App,
    ) -> bool {
        let mut state = self.0.borrow_mut();
        if state.pending.is_some() {
            return true;
        }
        let origin = state.current(window, remote);
        let candidate = match &origin {
            Some(origin) => state.next(origin, direction, remote),
            None => state.first(remote),
        };
        if direction.vertical()
            && let Some(origin) = origin
            && let Some((group, list, index)) = virtual_row(&origin)
            && candidate
                .as_ref()
                .and_then(virtual_row)
                .is_none_or(|(other, _, _)| other != group)
            && let Some(row) = adjacent_row(index, list.item_count(), direction)
        {
            let previous = list.logical_scroll_top();
            list.scroll_to_reveal_item(row);
            let current = list.logical_scroll_top();
            if (previous.item_ix, previous.offset_in_item)
                != (current.item_ix, current.offset_in_item)
            {
                state.pending = Some(Pending {
                    scope: state.scope.clone(),
                    origin,
                    direction,
                    remote,
                    group,
                    row,
                });
                window.refresh();
                return true;
            }
        }
        if let Some(target) = candidate {
            state.focus(target, remote, window);
            true
        } else {
            false
        }
    }

    /// Activate a visible control in the current scope. With no focused control,
    /// the first Select highlights a control so a second Select has a target.
    pub fn select(&self, remote: bool, window: &mut Window, cx: &mut App) -> bool {
        let (handled, activation) = self.select_target(remote, window);
        if let Some(target) = activation {
            let scope = target.scope;
            let key = target.key;
            let navigation = self.clone();
            window.defer(cx, move |window, cx| {
                let activate = navigation
                    .0
                    .borrow()
                    .current(window, remote)
                    .filter(|target| target.scope == scope && target.key == key)
                    .map(|target| target.activate);
                if let Some(activate) = activate {
                    activate(window, cx);
                }
            });
        }
        handled
    }

    /// Select without deferring. The caller runs the registered payload with its
    /// current view and authorization lease before returning to the UI loop.
    pub fn select_payload(&self, remote: bool, window: &mut Window) -> (bool, Option<Rc<dyn Any>>) {
        let (handled, target) = self.select_target(remote, window);
        (handled, target.and_then(|target| target.payload))
    }

    fn select_target(&self, remote: bool, window: &mut Window) -> (bool, Option<Target>) {
        let mut state = self.0.borrow_mut();
        if state.pending.is_some() {
            return (true, None);
        }
        if let Some(target) = state
            .current(window, remote)
            .filter(|target| !target.visible().is_empty())
        {
            state.focus(target.clone(), remote, window);
            (true, Some(target))
        } else if let Some(first) = state.first(remote) {
            state.focus(first, remote, window);
            (true, None)
        } else {
            (false, None)
        }
    }

    fn finish_frame(&self, window: &mut Window) {
        let mut state = self.0.borrow_mut();
        if let Some(pending) = state
            .pending
            .take()
            .filter(|pending| pending.scope == state.scope)
        {
            let next = state
                .targets
                .iter()
                .filter(|target| {
                    target.eligible(&state.scope, pending.remote)
                        && !target.visible().is_empty()
                        && virtual_row(target).is_some_and(|(group, _, index)| {
                            group == pending.group
                                && if pending.direction.forward() {
                                    index >= pending.row
                                } else {
                                    index <= pending.row
                                }
                        })
                })
                .min_by_key(|target| {
                    let (_, _, index) = virtual_row(target).expect("filtered to list rows");
                    (
                        index.abs_diff(pending.row),
                        cross_distance(pending.origin.bounds, target.bounds, pending.direction)
                            .0
                            .to_bits(),
                    )
                })
                .cloned();
            if let Some(next) = next {
                state.focus(next, pending.remote, window);
            }
        }
        if std::mem::take(&mut state.restore)
            && state.active
            && !state
                .targets
                .iter()
                .any(|target| target.focus.is_focused(window))
            && let Some(location) = state.locations.get(&state.scope)
            && let Some(target) = state.targets.iter().find(|target| {
                target.eligible(&state.scope, location.remote)
                    && target.key == location.key
                    && !target.visible().is_empty()
            })
        {
            window.focus(&target.focus);
        }
    }
}

impl State {
    fn set_scope(&mut self, scope: SharedString) {
        if scope != self.scope {
            self.scope = scope;
            self.pending = None;
            self.restore = self.locations.contains_key(&self.scope);
        }
    }

    fn current(&self, window: &Window, remote: bool) -> Option<Target> {
        self.targets
            .iter()
            .find(|target| target.eligible(&self.scope, remote) && target.focus.is_focused(window))
            .cloned()
    }

    fn first(&self, remote: bool) -> Option<Target> {
        let eligible = self
            .targets
            .iter()
            .filter(|target| target.eligible(&self.scope, remote));
        eligible
            .clone()
            .find(|target| !target.visible().is_empty())
            .or_else(|| {
                let mut eligible = eligible;
                eligible.find(|target| can_reveal(target))
            })
            .cloned()
    }

    fn next(&self, origin: &Target, direction: Direction, remote: bool) -> Option<Target> {
        self.targets
            .iter()
            .filter(|target| {
                target.eligible(&self.scope, remote)
                    && target.key != origin.key
                    && (!target.visible().is_empty() || can_reveal(target))
            })
            .filter_map(|target| {
                let score = rank(origin.geometry(), target.geometry(), direction)?;
                Some((target, score))
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(target, _)| target.clone())
    }

    fn focus(&mut self, target: Target, remote: bool, window: &mut Window) {
        self.active = true;
        self.restore = false;
        reveal(&target);
        self.locations.insert(
            target.scope.clone(),
            Location {
                key: target.key,
                remote,
            },
        );
        window.focus(&target.focus);
        window.refresh();
    }
}

fn adjacent_row(index: usize, count: usize, direction: Direction) -> Option<usize> {
    if direction.forward() {
        (index + 1 < count).then_some(index + 1)
    } else {
        index.checked_sub(1)
    }
}

fn virtual_row(target: &Target) -> Option<(&'static str, &ListState, usize)> {
    target.scroll.iter().rev().find_map(|region| match region {
        ScrollRegion::Row {
            group,
            state,
            index,
        } => Some((*group, state, *index)),
        ScrollRegion::View { .. } => None,
    })
}

fn axis_delta(start: Pixels, end: Pixels, low: Pixels, high: Pixels) -> Pixels {
    if start < low {
        low - start
    } else if end > high {
        (high - end).max(low - start)
    } else {
        px(0.)
    }
}

fn scroll_delta(
    handle: &ScrollHandle,
    axis: Point<bool>,
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
) -> Point<Pixels> {
    let viewport = handle.bounds().intersect(&clip);
    if viewport.is_empty() {
        return Point::default();
    }
    let offset = handle.offset();
    let max = handle.max_offset();
    Point::new(
        if axis.x {
            let x = axis_delta(
                bounds.left(),
                bounds.right(),
                viewport.left(),
                viewport.right(),
            );
            (offset.x + x).clamp(-max.width, px(0.)) - offset.x
        } else {
            px(0.)
        },
        if axis.y {
            let y = axis_delta(
                bounds.top(),
                bounds.bottom(),
                viewport.top(),
                viewport.bottom(),
            );
            (offset.y + y).clamp(-max.height, px(0.)) - offset.y
        } else {
            px(0.)
        },
    )
}

fn can_reveal(target: &Target) -> bool {
    target.scroll.iter().any(|region| match region {
        ScrollRegion::View { handle, axis } => {
            let clip = if target.clip.is_empty() {
                handle.bounds()
            } else {
                target.clip
            };
            scroll_delta(handle, *axis, target.bounds, clip) != Point::default()
        }
        ScrollRegion::Row { state, .. } => {
            let viewport = state.viewport_bounds();
            !viewport.is_empty()
                && axis_delta(
                    target.bounds.top(),
                    target.bounds.bottom(),
                    viewport.top(),
                    viewport.bottom(),
                ) != px(0.)
        }
    })
}

fn reveal(target: &Target) {
    let mut bounds = target.bounds;
    for region in target.scroll.iter().rev() {
        match region {
            ScrollRegion::View { handle, axis } => {
                let delta = scroll_delta(handle, *axis, bounds, handle.bounds());
                handle.set_offset(handle.offset() + delta);
                bounds.origin += delta;
            }
            ScrollRegion::Row { state, .. } => {
                let viewport = state.viewport_bounds();
                let delta = axis_delta(
                    bounds.top(),
                    bounds.bottom(),
                    viewport.top(),
                    viewport.bottom(),
                );
                state.scroll_by(-delta);
                bounds.origin.y += delta;
            }
        }
    }
}

fn cross_distance(
    origin: Bounds<Pixels>,
    target: Bounds<Pixels>,
    direction: Direction,
) -> (f32, f32) {
    let (a1, a2, b1, b2) = if direction.vertical() {
        (origin.left(), origin.right(), target.left(), target.right())
    } else {
        (origin.top(), origin.bottom(), target.top(), target.bottom())
    };
    (
        f32::from(((a1 + a2) - (b1 + b2)).abs()) / 2.,
        f32::from((b1 - a2).max(a1 - b2).max(px(0.))),
    )
}

fn rank(origin: Bounds<Pixels>, target: Bounds<Pixels>, direction: Direction) -> Option<f32> {
    let (a1, a2, b1, b2) = if direction.vertical() {
        (origin.top(), origin.bottom(), target.top(), target.bottom())
    } else {
        (origin.left(), origin.right(), target.left(), target.right())
    };
    let primary = f32::from(if direction.forward() {
        b1 + b2 - a1 - a2
    } else {
        a1 + a2 - b1 - b2
    }) / 2.;
    if primary <= 1. {
        return None;
    }
    let gap = f32::from(if direction.forward() {
        b1 - a2
    } else {
        a1 - b2
    })
    .max(0.);
    let (cross_center, cross_gap) = cross_distance(origin, target, direction);
    if cross_gap > 0. && primary < cross_center * 0.3 {
        return None;
    }
    Some(gap + primary * 0.2 + cross_center * 0.35 + cross_gap * 2.5)
}

struct Marker {
    navigation: SpatialFocus,
    key: ElementId,
    focus: FocusHandle,
    remote: bool,
    activate: Activate,
    payload: Option<Rc<dyn Any>>,
}

impl IntoElement for Marker {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Marker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // Paint runs after GPUI has committed layout and resolved any autoscroll.
        let mut state = self.navigation.0.borrow_mut();
        let scope = state.painting_scope.as_ref().unwrap_or(&state.base).clone();
        if scope != state.scope || bounds.is_empty() {
            return;
        }
        let clip = window.content_mask().bounds;
        let scroll = state.painting_scroll.clone();
        state.targets.push(Target {
            key: self.key.clone(),
            scope: scope.clone(),
            focus: self.focus.clone(),
            bounds,
            clip,
            scroll,
            remote: self.remote,
            activate: self.activate.clone(),
            payload: self.payload.clone(),
        });
        if state.active && !state.painting_frame && self.focus.is_focused(window) {
            let target = state.targets.last().expect("target registered above");
            paint_ring(target, window, cx);
        }
        if !state.scheduled && (state.pending.is_some() || state.restore) {
            state.scheduled = true;
            let navigation = self.navigation.clone();
            window.defer(cx, move |window, _| navigation.finish_frame(window));
        }
    }
}

fn paint_ring(target: &Target, window: &mut Window, cx: &mut App) {
    if target.visible().is_empty() {
        return;
    }
    let video_control = target.scope.as_ref().starts_with("player")
        || matches!(&target.key, ElementId::Name(name) if name.as_ref().starts_with("mini-"));
    let dark = video_control || crate::Palette::for_window(window, cx).is_dark;
    let (ring, edge) = if dark {
        (0x76bdff, 0x143954)
    } else {
        (0x124fa1, 0xf6faff)
    };
    let ring =
        outline(target.bounds.dilate(px(4.)), rgb(ring), Default::default()).corner_radii(px(6.));
    window.with_content_mask(
        Some(gpui::ContentMask {
            bounds: target.clip,
        }),
        |window| {
            window.paint_quad(ring.clone().border_color(rgb(edge)).border_widths(px(4.)));
            window.paint_quad(ring.border_widths(px(3.)));
        },
    );
}

enum ContainerKind {
    Frame,
    Scope(SharedString),
    Scroll(ScrollRegion),
}

struct Container<E> {
    navigation: SpatialFocus,
    child: E,
    kind: ContainerKind,
}

impl<E: Element> IntoElement for Container<E> {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl<E: Styled> Styled for Container<E> {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.child.style()
    }
}

impl<E: Element> Element for Container<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.child.id()
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.child.source_location()
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.child.request_layout(id, inspector, window, cx)
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child
            .prepaint(id, inspector, bounds, layout, window, cx)
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (previous_scope, previous_frame, first_target) = {
            let mut state = self.navigation.0.borrow_mut();
            let previous_frame = state.painting_frame;
            let first_target = state.targets.len();
            let previous_scope = match &self.kind {
                ContainerKind::Frame => {
                    state.painting_frame = true;
                    None
                }
                ContainerKind::Scope(scope) => state.painting_scope.replace(scope.clone()),
                ContainerKind::Scroll(region) => {
                    state.painting_scroll.push(region.clone());
                    None
                }
            };
            (previous_scope, previous_frame, first_target)
        };
        self.child
            .paint(id, inspector, bounds, layout, prepaint, window, cx);
        let mut state = self.navigation.0.borrow_mut();
        match &self.kind {
            ContainerKind::Frame => {
                state.painting_frame = previous_frame;
                if state.active
                    && !previous_frame
                    && let Some(target) = state.targets[first_target..]
                        .iter()
                        .find(|target| target.focus.is_focused(window))
                {
                    paint_ring(target, window, cx);
                }
            }
            ContainerKind::Scope(_) => state.painting_scope = previous_scope,
            ContainerKind::Scroll(_) => {
                state.painting_scroll.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn directional_rank_keeps_rows_and_columns_aligned() {
        let origin = rect(100., 100., 90., 40.);
        let below = rect(120., 166., 80., 40.);
        let diagonal = rect(215., 160., 80., 40.);
        let staggered_neighbor = rect(200., 109., 80., 40.);
        assert!(rank(origin, below, Direction::Down) < rank(origin, diagonal, Direction::Down));
        assert_eq!(rank(origin, staggered_neighbor, Direction::Down), None);
        assert_eq!(rank(origin, below, Direction::Up), None);
        assert_eq!(rank(origin, below, Direction::Left), None);
        assert!(rank(origin, staggered_neighbor, Direction::Right).is_some());
    }

    #[test]
    fn remote_card_menu_follows_the_controller_only() {
        let nav = SpatialFocus::default();
        nav.begin_frame("main");
        let card = ElementId::from("poster");
        let menu = ElementId::from("menu");
        for (key, remote, visible) in [
            (card.clone(), true, true),
            (menu.clone(), true, true),
            ("other".into(), true, false),
            (card.clone(), false, false),
        ] {
            nav.0.borrow_mut().active = true;
            nav.0
                .borrow_mut()
                .locations
                .insert("main".into(), Location { key, remote });
            assert_eq!(nav.remote_focus_on(&card, &menu), visible);
            nav.0.borrow_mut().active = false;
            assert!(!nav.remote_focus_on(&card, &menu));
        }
    }

    #[test]
    fn active_scope_survives_frames_and_remembers_its_opener() {
        let navigation = SpatialFocus::default();
        navigation.begin_frame("main");
        navigation.0.borrow_mut().locations.insert(
            "main".into(),
            Location {
                key: "opener".into(),
                remote: true,
            },
        );
        navigation.set_scope("modal");
        navigation.begin_frame("main");
        navigation.set_scope("modal");
        assert_eq!(navigation.0.borrow().scope.as_ref(), "modal");
        assert!(!navigation.0.borrow().restore);
        navigation.set_scope("main");
        let state = navigation.0.borrow();
        assert!(state.restore);
        assert_eq!(state.locations[&state.scope].key, ElementId::from("opener"));
    }

    #[test]
    fn reveal_moves_the_least_distance_and_preserves_a_large_targets_leading_edge() {
        assert_eq!(axis_delta(px(80.), px(130.), px(0.), px(100.)), px(-30.));
        assert_eq!(axis_delta(px(-12.), px(30.), px(0.), px(100.)), px(12.));
        assert_eq!(axis_delta(px(10.), px(130.), px(0.), px(100.)), px(-10.));
        assert_eq!(axis_delta(px(3.), px(90.), px(0.), px(100.)), px(0.));
    }

    #[cfg(target_os = "linux")]
    mod native {
        use super::*;
        use gpui::{
            AnyWindowHandle, AppContext, Application, Context, ListAlignment, Render, WindowBounds,
            WindowOptions, list,
        };

        struct Probe {
            navigation: SpatialFocus,
            list: ListState,
            modal_open: bool,
        }

        impl Render for Probe {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.navigation.begin_frame("main");
                self.navigation
                    .set_scope(if self.modal_open { "modal" } else { "main" });
                let opener = self.navigation.target_payload(
                    gpui::div().id("opener").h(px(32.)).w(px(150.)),
                    "opener",
                    true,
                    |_, _| {},
                    Rc::new("open"),
                    cx,
                );
                let state = self.list.clone();
                let navigation = self.navigation.clone();
                let list = list(self.list.clone(), move |index, _, cx| {
                    navigation
                        .virtual_row(
                            "test-list",
                            &state,
                            index,
                            navigation.target_payload(
                                gpui::div().id(("row", index)).h(px(48.)).w(px(150.)),
                                ("row", index),
                                true,
                                |_, _| {},
                                Rc::new(index),
                                cx,
                            ),
                        )
                        .into_any_element()
                });
                gpui::div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(opener)
                    .child(list.h(px(125.)))
                    .when(self.modal_open, |root| {
                        root.child(
                            self.navigation.scoped(
                                "modal",
                                gpui::div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .flex()
                                    .flex_col()
                                    .child(self.navigation.target_payload(
                                        gpui::div().id("local").size(px(32.)),
                                        "local",
                                        false,
                                        |_, _| {},
                                        Rc::new("local"),
                                        cx,
                                    ))
                                    .child(self.navigation.target_payload(
                                        gpui::div().id("close").size(px(32.)),
                                        "close",
                                        true,
                                        |_, _| {},
                                        Rc::new("close"),
                                        cx,
                                    )),
                            ),
                        )
                    })
            }
        }

        #[test]
        #[ignore = "requires a native X11 or Wayland display"]
        fn painted_targets_trap_and_restore_focus_and_reveal_virtual_rows() {
            Application::new().run(|cx| {
                let navigation = SpatialFocus::default();
                let window = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(rect(30., 30., 600., 420.))),
                            ..WindowOptions::default()
                        },
                        |_, cx| {
                            cx.new(|_| Probe {
                                navigation: navigation.clone(),
                                list: ListState::new(30, ListAlignment::Top, px(120.)),
                                modal_open: false,
                            })
                        },
                    )
                    .unwrap();
                let handle: AnyWindowHandle = window.into();
                let redraw = |cx: &mut App| {
                    handle
                        .update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear();
                            navigation.finish_frame(window);
                        })
                        .unwrap()
                };
                redraw(cx);
                handle
                    .update(cx, |_, window, cx| {
                        assert!(navigation.navigate_from(Direction::Down, true, window, cx));
                        let (_, action) = navigation.select_payload(true, window);
                        assert_eq!(*action.unwrap().downcast::<&str>().unwrap(), "open");
                    })
                    .unwrap();
                window
                    .update(cx, |view, _, _| view.modal_open = true)
                    .unwrap();
                redraw(cx);
                handle
                    .update(cx, |_, window, cx| {
                        assert!(navigation.navigate_from(Direction::Down, true, window, cx));
                        let (_, action) = navigation.select_payload(true, window);
                        assert_eq!(*action.unwrap().downcast::<&str>().unwrap(), "close");
                        assert!(!navigation.navigate_from(Direction::Up, true, window, cx));
                    })
                    .unwrap();
                window
                    .update(cx, |view, _, _| view.modal_open = false)
                    .unwrap();
                redraw(cx);
                handle
                    .update(cx, |_, window, _| {
                        let (_, action) = navigation.select_payload(true, window);
                        assert_eq!(*action.unwrap().downcast::<&str>().unwrap(), "open");
                    })
                    .unwrap();
                for expected in 0..15 {
                    handle
                        .update(cx, |_, window, cx| {
                            assert!(navigation.navigate_from(Direction::Down, true, window, cx));
                        })
                        .unwrap();
                    redraw(cx);
                    redraw(cx);
                    handle
                        .update(cx, |_, window, _| {
                            let (_, action) = navigation.select_payload(true, window);
                            assert_eq!(*action.unwrap().downcast::<usize>().unwrap(), expected);
                        })
                        .unwrap();
                }
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
        }

        #[test]
        #[ignore = "requires a native X11 or Wayland display"]
        fn downloads_down_reveals_and_activates_a_later_title() {
            use std::collections::HashSet;

            use gpui::Keystroke;

            use crate::{
                Command, DownloadAction, DownloadId, DownloadItem, DownloadState, DownloadTitle,
                DownloadsView, IconAssets, KadrView, MediaCard, RemoteNavigationCommand, Section,
                UiEvent,
            };

            Application::new().with_assets(IconAssets).run(|cx| {
                let window = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(rect(30., 30., 800., 480.))),
                            ..WindowOptions::default()
                        },
                        |_, cx| cx.new(|_| KadrView::new()),
                    )
                    .unwrap();
                let view = window
                    .update(cx, |view, _, cx| {
                        let titles = (1..=8)
                            .map(|id| DownloadTitle {
                                media: MediaCard {
                                    id: format!("trakt:movie:{id}"),
                                    title: format!("Download {id}"),
                                    ..MediaCard::default()
                                },
                                items: vec![DownloadItem {
                                    id: DownloadId::new(id),
                                    episode: None,
                                    state: DownloadState::Ready,
                                    verified_bytes: 4096,
                                    total_bytes: Some(4096),
                                    quality: None,
                                    language: None,
                                }],
                            })
                            .collect();
                        view.set_downloads(
                            DownloadsView {
                                titles,
                                ..Default::default()
                            },
                            cx,
                        );
                        view.run_command(&Command::Navigate(Section::Transfers), cx);
                        cx.entity()
                    })
                    .unwrap();
                let handle: AnyWindowHandle = window.into();
                let redraw = |cx: &mut App| {
                    handle
                        .update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear();
                        })
                        .unwrap();
                };
                redraw(cx);

                let navigation = view.read(cx).spatial.clone();
                let card = |id| ElementId::from((ElementId::from("download-card"), id));
                let first = card("trakt:movie:1");
                let last = card("trakt:movie:8");
                let watch = ElementId::from(("play-download", 8_u64));
                let target = |key: &ElementId| {
                    navigation
                        .0
                        .borrow()
                        .targets
                        .iter()
                        .find(|target| &target.key == key)
                        .unwrap_or_else(|| panic!("missing focus target {key}"))
                        .clone()
                };
                let mut keys = HashSet::new();
                for target in &navigation.0.borrow().targets {
                    assert!(
                        keys.insert(target.key.clone()),
                        "duplicate focus key {}",
                        target.key
                    );
                }
                assert!(target(&last).visible().is_empty());
                handle
                    .update(cx, |_, window, _| window.focus(&target(&first).focus))
                    .unwrap();

                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| events.borrow_mut().push(event.clone())
                });
                let remote = |cx: &mut App, command| {
                    assert!(
                        window
                            .update(cx, |view, window, cx| {
                                view.dispatch_remote_navigation(command, window, cx)
                            })
                            .unwrap()
                    );
                };
                let focused = |cx: &mut App, key| {
                    handle
                        .update(cx, |_, window, _| target(key).focus.is_focused(window))
                        .unwrap()
                };
                let navigate = |cx: &mut App, direction| {
                    remote(cx, RemoteNavigationCommand::Navigate(direction));
                    redraw(cx);
                };
                for _ in 0..16 {
                    navigate(cx, Direction::Down);
                    if focused(cx, &last) {
                        break;
                    }
                }
                assert!(focused(cx, &last));
                assert!(!target(&last).visible().is_empty());

                navigate(cx, Direction::Down);
                if !focused(cx, &watch) {
                    navigate(cx, Direction::Left);
                }
                assert!(focused(cx, &watch));
                remote(cx, RemoteNavigationCommand::Select);
                let play = UiEvent::Download(DownloadAction::Play(DownloadId::new(8)));
                assert_eq!(events.borrow().as_slice(), std::slice::from_ref(&play));

                redraw(cx);
                handle
                    .update(cx, |_, window, cx| {
                        assert!(window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx));
                    })
                    .unwrap();
                assert_eq!(events.borrow().as_slice(), [play.clone(), play]);
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
        }
    }
}
