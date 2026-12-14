#![deny(unsafe_op_in_unsafe_fn)]

use std::{
    cell::{Cell, RefCell},
    mem::ManuallyDrop,
    num::NonZeroIsize,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    rc::{Rc, Weak},
    str::FromStr,
    sync::{Arc, Once, OnceLock, atomic::AtomicBool},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use futures::channel::oneshot::{self, Receiver};
use gpui_util::ResultExt;
use raw_window_handle as rwh;
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        Graphics::Gdi::*,
        System::{
            Com::*, DataExchange::RegisterClipboardFormatW, Diagnostics::Debug::MessageBeep,
            LibraryLoader::*, Memory::*, Ole::*, SystemServices::*,
        },
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::direct_manipulation::DirectManipulationHandler;
use crate::graphics::{GraphicsRenderer, GraphicsSession};
use crate::*;
use gpui::*;

pub(crate) struct WindowsWindow {
    inner: Rc<WindowsWindowInner>,
}

impl std::ops::Deref for WindowsWindow {
    type Target = WindowsWindowInner;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

pub(crate) struct WindowsWindowState {
    pub(crate) origin: Cell<Point<Pixels>>,
    pub(crate) logical_size: Cell<Size<Pixels>>,
    pub(crate) min_size: Option<Size<Pixels>>,
    fullscreen_restore_bounds: Cell<Bounds<Pixels>>,
    pub(crate) border_offset: WindowBorderOffset,
    pub(crate) window_theme: RefCell<Option<Owned<HTHEME>>>,
    pub(crate) appearance: Cell<WindowAppearance>,
    background_appearance: Cell<WindowBackgroundAppearance>,
    pub(crate) scale_factor: Cell<f32>,
    pub(crate) restore_from_minimized: Cell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,

    pub(crate) callbacks: Callbacks,
    pub(crate) frame_signal: Arc<PlatformFrameSignal>,
    pub(crate) input_handler: Cell<Option<PlatformInputHandler>>,
    pub(crate) ime_enabled: Cell<bool>,
    pub(crate) pending_surrogate: Cell<Option<u16>>,
    pub(crate) last_reported_modifiers: Cell<Option<Modifiers>>,
    pub(crate) last_reported_capslock: Cell<Option<Capslock>>,
    pub(crate) hovered: Cell<bool>,
    pub(crate) mouse_tracking: Cell<bool>,
    pub(crate) last_visibility: Cell<Option<WindowVisibility>>,
    pub(crate) direct_manipulation: DirectManipulationHandler,
    pub(crate) pen: crate::pen::PenInput,

    pub(crate) renderer: RefCell<GraphicsRenderer>,
    /// Set when the next `draw_window` call must be treated as a forced
    /// render. Used after a GPU device-lost recovery, where the next frame
    /// must both re-enable drawing (via `mark_drawable`) and bypass the GPUI
    /// view cache (which would otherwise replay stale atlas tile references
    /// from the previous frame),
    /// and when a forced render was requested while another draw was in
    /// progress and had to be deferred.
    pub(crate) force_render_pending: Cell<bool>,

    pub(crate) click_state: ClickState,
    pub(crate) current_cursor: Cell<Option<HCURSOR>>,
    /// Shared with [`WindowsPlatformState::cursor_visible`].
    pub(crate) cursor_visible: Arc<AtomicBool>,
    pub(crate) nc_button_pressed: Cell<Option<u32>>,

    pub(crate) display: Cell<WindowsDisplay>,
    /// Shared with [`WindowsPlatformState::draw_coordinator`] and every other window.
    pub(crate) draw_coordinator: Rc<DrawCoordinator>,
    fullscreen: Cell<Option<StyleAndBounds>>,
    pending_show: Cell<Option<SHOW_WINDOW_CMD>>,
    hwnd: HWND,
    pub(crate) a11y: A11yState,
    last_drag_session_cursor: Cell<Option<(i32, i32)>>,
    pub(crate) mouse_position: Cell<Point<Pixels>>,
}

pub(crate) struct WindowsWindowInner {
    hwnd: HWND,
    platform: Weak<WindowsPlatformInner>,
    pub(crate) destroyed: Cell<bool>,
    pub(crate) dialog_owner: Rc<crate::dialog::DialogOwner>,
    drop_target_helper: IDropTargetHelper,
    pub(crate) state: WindowsWindowState,
    system_settings: WindowsSystemSettings,
    pub(crate) handle: AnyWindowHandle,
    pub(crate) kind: WindowKind,
    pub(crate) hide_title_bar: bool,
    pub(crate) is_movable: bool,
    pub(crate) is_resizable: bool,
    pub(crate) is_minimizable: bool,
    pub(crate) executor: ForegroundExecutor,
    pub(crate) validation_number: usize,
    pub(crate) main_receiver: PriorityQueueReceiver<RunnableVariant>,
    pub(crate) platform_window_handle: HWND,
    pub(crate) parent_hwnd: Option<HWND>,
    windows_build_number: u32,
}

impl WindowsWindowState {
    fn new(
        hwnd: HWND,
        graphics: &GraphicsSession,
        client_bounds: Bounds<DevicePixels>,
        restore_bounds: Bounds<DevicePixels>,
        fullscreen: Option<StyleAndBounds>,
        current_cursor: Option<HCURSOR>,
        cursor_visible: Arc<AtomicBool>,
        display: WindowsDisplay,
        min_size: Option<Size<Pixels>>,
        appearance: WindowAppearance,
        use_extended_srgb: bool,
        draw_coordinator: Rc<DrawCoordinator>,
        border_offset: WindowBorderOffset,
        pen_settings: Rc<crate::pen::PenSettings>,
    ) -> Result<Self> {
        let scale_factor = {
            let monitor_dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
            monitor_dpi / USER_DEFAULT_SCREEN_DPI as f32
        };
        let origin = logical_point(
            client_bounds.origin.x.0 as f32,
            client_bounds.origin.y.0 as f32,
            scale_factor,
        );
        let logical_size = client_bounds.size.to_pixels(scale_factor);
        let fullscreen_restore_bounds = Bounds {
            origin: logical_point(
                restore_bounds.origin.x.0 as f32,
                restore_bounds.origin.y.0 as f32,
                scale_factor,
            ),
            size: restore_bounds.size.to_pixels(scale_factor),
        };
        let restore_from_minimized = None;
        let font_params = system_font_rendering_params();
        #[cfg(feature = "d3d11")]
        let font_params = font_params.into();
        let mut renderer = graphics.create_renderer(hwnd, font_params, use_extended_srgb)?;
        renderer.resize(client_bounds.size);
        let callbacks = Callbacks::default();
        let input_handler = None;
        let pending_surrogate = None;
        let last_reported_modifiers = None;
        let last_reported_capslock = None;
        let hovered = false;
        let click_state = ClickState::new();
        let nc_button_pressed = None;

        let direct_manipulation = DirectManipulationHandler::new(hwnd, scale_factor)
            .context("initializing Direct Manipulation")?;

        Ok(Self {
            origin: Cell::new(origin),
            logical_size: Cell::new(logical_size),
            fullscreen_restore_bounds: Cell::new(fullscreen_restore_bounds),
            border_offset,
            window_theme: RefCell::new(None),
            appearance: Cell::new(appearance),
            background_appearance: Cell::new(WindowBackgroundAppearance::Opaque),
            scale_factor: Cell::new(scale_factor),
            restore_from_minimized: Cell::new(restore_from_minimized),
            min_size,
            callbacks,
            frame_signal: Arc::new(PlatformFrameSignal::new()),
            input_handler: Cell::new(input_handler),
            ime_enabled: Cell::new(true),
            pending_surrogate: Cell::new(pending_surrogate),
            last_reported_modifiers: Cell::new(last_reported_modifiers),
            last_reported_capslock: Cell::new(last_reported_capslock),
            hovered: Cell::new(hovered),
            mouse_tracking: Cell::new(false),
            last_visibility: Cell::new(None),
            renderer: RefCell::new(renderer),
            force_render_pending: Cell::new(false),
            click_state,
            current_cursor: Cell::new(current_cursor),
            cursor_visible,
            nc_button_pressed: Cell::new(nc_button_pressed),
            display: Cell::new(display),
            fullscreen: Cell::new(fullscreen),
            pending_show: Cell::new(None),
            hwnd,
            draw_coordinator,
            direct_manipulation,
            pen: crate::pen::PenInput::new(hwnd, pen_settings),
            a11y: A11yState::default(),
            last_drag_session_cursor: Cell::new(None),
            mouse_position: Cell::new(Point::default()),
        })
    }

    #[inline]
    pub(crate) fn is_fullscreen(&self) -> bool {
        self.fullscreen.get().is_some()
    }

    pub(crate) fn is_maximized(&self) -> bool {
        !self.is_fullscreen() && unsafe { IsZoomed(self.hwnd) }.as_bool()
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: self.origin.get(),
            size: self.logical_size.get(),
        }
    }

    fn placement(&self) -> Result<WINDOWPLACEMENT> {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: The window is alive and placement has the required length.
        unsafe { GetWindowPlacement(self.hwnd, &mut placement) }
            .context("failed to get window placement")?;
        Ok(placement)
    }

    // Calculate the bounds used for saving and whether the window is maximized.
    fn calculate_window_bounds(&self) -> (Bounds<Pixels>, bool) {
        let placement = self.placement().log_err().unwrap_or_default();
        (
            calculate_client_rect(
                placement.rcNormalPosition,
                &self.border_offset,
                self.scale_factor.get(),
            ),
            placement.showCmd == SW_SHOWMAXIMIZED.0 as u32,
        )
    }

    fn window_bounds(&self) -> WindowBounds {
        let (bounds, maximized) = self.calculate_window_bounds();

        if self.is_fullscreen() {
            WindowBounds::Fullscreen(self.fullscreen_restore_bounds.get())
        } else if maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }

    /// get the logical size of the app's drawable area.
    ///
    /// Currently, GPUI uses the logical size of the app to handle mouse interactions (such as
    /// whether the mouse collides with other elements of GPUI).
    fn content_size(&self) -> Size<Pixels> {
        self.logical_size.get()
    }
}

impl WindowsWindowInner {
    pub(crate) fn unregister(&self) {
        if let Some(platform) = self.platform.upgrade() {
            platform.unregister_window(self.hwnd);
        }
    }

    /// Whether the window is being presented: shown and not minimized. Windows
    /// has no notification for a window fully covered by other windows, so
    /// that case reports `Visible`.
    pub(crate) fn visibility(&self) -> WindowVisibility {
        if is_window_presentable(self.hwnd) {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }

    fn new(context: &mut WindowCreateContext, hwnd: HWND) -> Result<Rc<Self>> {
        let state = WindowsWindowState::new(
            hwnd,
            &context.graphics,
            context.client_bounds,
            context.restore_bounds,
            context.fullscreen,
            context.current_cursor,
            context.cursor_visible.clone(),
            context.display,
            context.min_size,
            context.appearance,
            context.use_extended_srgb,
            context.draw_coordinator.clone(),
            context.border_offset.clone(),
            context.pen_settings.clone(),
        )?;

        Ok(Rc::new(Self {
            hwnd,
            platform: context.platform.clone(),
            destroyed: Cell::new(false),
            dialog_owner: crate::dialog::DialogOwner::new(hwnd),
            drop_target_helper: context.drop_target_helper.clone(),
            state,
            handle: context.handle,
            kind: context.kind.clone(),
            hide_title_bar: context.hide_title_bar,
            is_movable: context.is_movable,
            is_resizable: context.is_resizable,
            is_minimizable: context.is_minimizable,
            executor: context.executor.clone(),
            validation_number: context.validation_number,
            main_receiver: context.main_receiver.clone(),
            platform_window_handle: context.platform_window_handle,
            system_settings: WindowsSystemSettings::new(),
            parent_hwnd: context.parent_hwnd,
            windows_build_number: context.windows_build_number,
        }))
    }

    // DWM can only measure the border once we have an HWND. Grow the restored
    // frame upwards before showing it, keeping the requested client bounds.
    fn reserve_visible_frame(&self) -> Result<()> {
        let top = visible_frame_thickness(self.hwnd)?;
        if top == 0 {
            return Ok(());
        }
        if let Some(mut restored) = self.state.fullscreen.get() {
            self.state.border_offset.set_top(top);
            restored.y -= top;
            restored.cy += top;
            self.state.fullscreen.set(Some(restored));
        } else {
            let mut placement = self.state.placement()?;
            placement.rcNormalPosition.top -= top;
            placement.showCmd = SW_HIDE.0 as u32;
            self.state.border_offset.set_top(top);
            // SAFETY: This placement belongs to the still-hidden window being created.
            if let Err(error) = unsafe { SetWindowPlacement(self.hwnd, &placement) } {
                self.state.border_offset.set_top(0);
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub(crate) fn request_window_menu(&self, screen_position: LPARAM) {
        // TrackPopupMenu pumps messages. Start it outside the GPUI update that requested it.
        // SAFETY: The message carries only the window token and signed screen coordinates.
        unsafe {
            PostMessageW(
                Some(self.hwnd),
                WM_GPUI_SHOW_WINDOW_MENU,
                WPARAM(self.validation_number),
                screen_position,
            )
        }
        .log_err();
    }

    fn toggle_fullscreen(self: &Rc<Self>) {
        let this = self.clone();
        self.executor
            .spawn(async move {
                let style = WINDOW_STYLE(get_window_long(this.hwnd, GWL_STYLE) as _);
                let (style, x, y, cx, cy) = match this.state.fullscreen.take() {
                    Some(windowed) => (
                        (style & !WINDOWED_STYLE) | windowed.style,
                        windowed.x,
                        windowed.y,
                        windowed.cx,
                        windowed.cy,
                    ),
                    None => {
                        let (window_bounds, _) = this.state.calculate_window_bounds();
                        this.state.fullscreen_restore_bounds.set(window_bounds);

                        let mut rc = RECT::default();
                        unsafe { GetWindowRect(this.hwnd, &mut rc) }
                            .context("failed to get window rect")
                            .log_err();
                        this.state.fullscreen.set(Some(StyleAndBounds {
                            style: style & WINDOWED_STYLE,
                            x: rc.left,
                            y: rc.top,
                            cx: rc.right - rc.left,
                            cy: rc.bottom - rc.top,
                        }));
                        let monitor = this.state.display.get().physical_bounds();
                        (
                            style & !FRAME_STYLE,
                            monitor.left().0,
                            monitor.top().0,
                            monitor.size.width.0,
                            monitor.size.height.0,
                        )
                    }
                };
                set_non_rude_hwnd(this.hwnd, !this.state.is_fullscreen());
                unsafe { set_window_long(this.hwnd, GWL_STYLE, style.0 as isize) };
                unsafe {
                    SetWindowPos(
                        this.hwnd,
                        None,
                        x,
                        y,
                        cx,
                        cy,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                }
                .log_err();
            })
            .detach();
    }

    fn show_initially(&self) {
        let Some(show) = self.state.pending_show.take() else {
            return;
        };
        if let Some(mut request_frame) = self.state.callbacks.request_frame.take() {
            request_frame(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
            self.state.callbacks.request_frame.set(Some(request_frame));
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, show);
        }
    }

    pub(crate) fn system_settings(&self) -> &WindowsSystemSettings {
        &self.system_settings
    }

    fn dispatch_drag_input(&self, input: PlatformInput) {
        if let Some(mut func) = self.state.callbacks.input.take() {
            func(input);
            self.state.callbacks.input.set(Some(func));
        }
    }

    /// `IDropSource` callbacks carry no position, so it is read from the cursor.
    fn emit_drag_session_moved(&self) {
        let mut cursor = POINT::default();
        unsafe {
            if GetCursorPos(&mut cursor).log_err().is_none() {
                return;
            }
        }
        if self.state.last_drag_session_cursor.get() == Some((cursor.x, cursor.y)) {
            return;
        }
        self.state
            .last_drag_session_cursor
            .set(Some((cursor.x, cursor.y)));

        let mut client_position = cursor;
        unsafe {
            ScreenToClient(self.hwnd, &mut client_position)
                .ok()
                .log_err();
        }
        let position = logical_point(
            client_position.x as f32,
            client_position.y as f32,
            self.state.scale_factor.get(),
        );
        self.dispatch_drag_input(PlatformInput::FileDrop(FileDropEvent::SessionMoved {
            position,
        }));
    }

    /// A Win32 modal loop owns the thread and never reaches the main loop's task
    /// processing, so without this a drag handler's work replays after the drop.
    fn run_pending_foreground_tasks(&self) {
        let mut runnables = self.main_receiver.clone().try_iter();
        while let Some(Ok(runnable)) = runnables.next() {
            WindowsDispatcher::execute_runnable(runnable);
        }
    }
}

#[derive(Default)]
pub(crate) struct Callbacks {
    pub(crate) request_frame: Cell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,
    pub(crate) input: Cell<Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>>,
    pub(crate) active_status_change: Cell<Option<Box<dyn FnMut(bool)>>>,
    pub(crate) visibility_change: Cell<Option<Box<dyn FnMut(WindowVisibility)>>>,
    pub(crate) hovered_status_change: Cell<Option<Box<dyn FnMut(bool)>>>,
    pub(crate) resize: Cell<Option<Box<dyn FnMut(Size<Pixels>, f32)>>>,
    pub(crate) moved: Cell<Option<Box<dyn FnMut()>>>,
    pub(crate) move_loop_ended: Cell<Option<Box<dyn FnMut()>>>,
    pub(crate) display_changed: Cell<Option<Box<dyn FnMut()>>>,
    pub(crate) should_close: Cell<Option<Box<dyn FnMut() -> bool>>>,
    pub(crate) close: Cell<Option<Box<dyn FnOnce()>>>,
    pub(crate) hit_test_window_control: Cell<Option<Box<dyn FnMut() -> Option<WindowControlArea>>>>,
    pub(crate) appearance_changed: Cell<Option<Box<dyn FnMut()>>>,
}

struct WindowCreateContext {
    inner: Option<Result<Rc<WindowsWindowInner>>>,
    handle: AnyWindowHandle,
    kind: WindowKind,
    hide_title_bar: bool,
    display: WindowsDisplay,
    is_movable: bool,
    is_resizable: bool,
    is_minimizable: bool,
    min_size: Option<Size<Pixels>>,
    executor: ForegroundExecutor,
    current_cursor: Option<HCURSOR>,
    cursor_visible: Arc<AtomicBool>,
    drop_target_helper: IDropTargetHelper,
    validation_number: usize,
    main_receiver: PriorityQueueReceiver<RunnableVariant>,
    platform_window_handle: HWND,
    platform: Weak<WindowsPlatformInner>,
    appearance: WindowAppearance,
    use_extended_srgb: bool,
    windows_build_number: u32,
    graphics: GraphicsSession,
    draw_coordinator: Rc<DrawCoordinator>,
    pen_settings: Rc<crate::pen::PenSettings>,
    parent_hwnd: Option<HWND>,
    border_offset: WindowBorderOffset,
    client_bounds: Bounds<DevicePixels>,
    restore_bounds: Bounds<DevicePixels>,
    fullscreen: Option<StyleAndBounds>,
}

impl WindowsWindow {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        params: WindowParams,
        creation_info: WindowCreationInfo,
    ) -> Result<Self> {
        // Native popups are not implemented on Windows yet. Rejecting lets callers fall back to
        // gpui's in-window popovers.
        if let WindowKind::AnchoredPopup(_) = params.kind {
            return Err(popup::PopupNotSupportedError.into());
        }

        let WindowCreationInfo {
            icon,
            executor,
            current_cursor,
            cursor_visible,
            drop_target_helper,
            validation_number,
            main_receiver,
            platform_window_handle,
            platform,
            windows_build_number,
            graphics,
            draw_coordinator,
            pen_settings,
        } = creation_info;
        register_window_class(icon);
        let parent_hwnd = if params.kind == WindowKind::Dialog {
            let parent_window = unsafe { GetActiveWindow() };
            if parent_window.is_invalid() {
                None
            } else {
                // Disable the parent window to make this dialog modal
                unsafe {
                    EnableWindow(parent_window, false).as_bool();
                };
                Some(parent_window)
            }
        } else {
            None
        };
        let hide_title_bar = params
            .titlebar
            .as_ref()
            .map(|titlebar| titlebar.appears_transparent)
            .unwrap_or(true);
        let window_name = HSTRING::from(
            params
                .titlebar
                .as_ref()
                .and_then(|titlebar| titlebar.title.as_ref())
                .map(|title| title.as_ref())
                .unwrap_or(""),
        );

        let (mut dwexstyle, dwstyle) =
            if params.kind == WindowKind::PopUp || params.kind == WindowKind::Overlay {
                let mut dwexstyle = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
                if params.kind == WindowKind::Overlay {
                    dwexstyle |= WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
                }
                (dwexstyle, WINDOW_STYLE(0x0))
            } else {
                let mut dwstyle = WS_SYSMENU;

                if params.is_resizable {
                    dwstyle |= WS_THICKFRAME | WS_MAXIMIZEBOX;
                }

                if params.is_minimizable {
                    dwstyle |= WS_MINIMIZEBOX;
                }
                let dwexstyle = if params.kind == WindowKind::Dialog {
                    dwstyle |= WS_POPUP | WS_CAPTION;
                    WS_EX_DLGMODALFRAME
                } else {
                    WS_EX_APPWINDOW
                };

                (dwexstyle, dwstyle)
            };
        let dwstyle = dwstyle | WS_CAPTION | WS_CLIPSIBLINGS;
        dwexstyle |= WS_EX_WINDOWEDGE;
        if graphics.uses_direct_composition() {
            dwexstyle |= WS_EX_NOREDIRECTIONBITMAP;
        }

        let hinstance = get_module_handle();
        let display = if let Some(display_id) = params.display_id {
            WindowsDisplay::new(display_id)
        } else {
            None
        }
        .or_else(WindowsDisplay::primary_monitor)
        .context("failed to find any monitor")?;
        let appearance = system_appearance().unwrap_or_default();
        // A window the app places, rather than one restored for the user, may
        // sit clear of every monitor.
        let restore_bounds = restore_bounds(
            display,
            params.window_bounds.get_bounds(),
            params.kind == WindowKind::Overlay || !params.focus,
        );
        let border_offset =
            WindowBorderOffset::new(dwstyle, dwexstyle, display.dpi(), hide_title_bar)?;
        let window_rect = calculate_window_rect(restore_bounds, &border_offset);
        let fullscreen = matches!(params.window_bounds, WindowBounds::Fullscreen(_));
        let monitor = display.physical_bounds();
        // What leaving fullscreen restores.
        let windowed = StyleAndBounds {
            style: dwstyle & WINDOWED_STYLE,
            x: window_rect.left,
            y: window_rect.top,
            cx: window_rect.right - window_rect.left,
            cy: window_rect.bottom - window_rect.top,
        };
        let created = match params.window_bounds {
            WindowBounds::Windowed(_) => StyleAndBounds {
                style: dwstyle,
                ..windowed
            },
            WindowBounds::Maximized(_) => StyleAndBounds {
                style: dwstyle | WS_MAXIMIZE,
                ..windowed
            },
            // `WS_POPUP` keeps Windows from adding `WS_CAPTION`.
            WindowBounds::Fullscreen(_) => StyleAndBounds {
                style: (dwstyle & !FRAME_STYLE) | WS_POPUP,
                x: monitor.left().0,
                y: monitor.top().0,
                cx: monitor.size.width.0,
                cy: monitor.size.height.0,
            },
        };
        let mut context = WindowCreateContext {
            inner: None,
            handle,
            kind: params.kind.clone(),
            hide_title_bar,
            display,
            is_movable: params.is_movable,
            is_resizable: params.is_resizable,
            is_minimizable: params.is_minimizable,
            min_size: params.window_min_size,
            executor,
            current_cursor,
            cursor_visible,
            drop_target_helper,
            validation_number,
            main_receiver,
            platform_window_handle,
            platform,
            appearance,
            use_extended_srgb: params.use_extended_srgb,
            windows_build_number,
            graphics,
            draw_coordinator,
            pen_settings,
            parent_hwnd,
            border_offset,
            client_bounds: if fullscreen { monitor } else { restore_bounds },
            restore_bounds,
            fullscreen: fullscreen.then_some(windowed),
        };
        let creation_result = unsafe {
            CreateWindowExW(
                dwexstyle,
                WINDOW_CLASS_NAME,
                &window_name,
                created.style,
                created.x,
                created.y,
                created.cx,
                created.cy,
                parent_hwnd,
                None,
                Some(hinstance.into()),
                Some(&context as *const _ as *const _),
            )
        };

        // Failure to create a `WindowsWindowState` can cause window creation to fail,
        // so check the inner result first.
        let this = context.inner.take().transpose()?;
        let hwnd = creation_result?;
        let this = this.unwrap();

        // An overlay may sit directly under the cursor, so both drag routing
        // and hit-testing must pass to the window below.
        if params.kind != WindowKind::Overlay {
            register_drag_drop(&this)?;
        } else {
            unsafe {
                let policy = DWMNCRP_DISABLED;
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_NCRENDERING_POLICY,
                    &policy as *const _ as _,
                    std::mem::size_of::<DWMNCRENDERINGPOLICY>() as u32,
                )
                .log_err();

                // An overlay must track the cursor from its first frame, so
                // DWM's open animation reads as latency.
                let disabled: BOOL = true.into();
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED,
                    &disabled as *const _ as _,
                    std::mem::size_of::<BOOL>() as u32,
                )
                .log_err();
            }
        }
        set_non_rude_hwnd(hwnd, !fullscreen);
        configure_dwm_dark_mode(hwnd, appearance);
        if matches!(params.kind, WindowKind::PopUp | WindowKind::Overlay) {
            hide_dwm_border(hwnd, windows_build_number);
        } else if hide_title_bar && windows_build_number >= 22000 {
            this.reserve_visible_frame().log_err();
        }
        // Both show the window in the state it was created in, while
        // `SW_SHOWNOACTIVATE` would restore a maximized window.
        let show = if params.show && !params.focus {
            SW_SHOWNA
        } else {
            SW_SHOW
        };
        this.state.pending_show.set(Some(show));

        if params.show {
            // Presenting the first frame and `ShowWindow` both need `App` to be
            // free, so show the window once the caller has returned.
            let window = this.clone();
            this.executor
                .spawn(async move { window.show_initially() })
                .detach();
        }

        Ok(Self { inner: this })
    }
}

impl rwh::HasWindowHandle for WindowsWindow {
    fn window_handle(&self) -> std::result::Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let raw = rwh::Win32WindowHandle::new(unsafe {
            NonZeroIsize::new_unchecked(self.inner.hwnd.0 as isize)
        })
        .into();
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw) })
    }
}

impl rwh::HasDisplayHandle for WindowsWindow {
    fn display_handle(&self) -> std::result::Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::windows())
    }
}

impl Drop for WindowsWindow {
    fn drop(&mut self) {
        if self.inner.destroyed.get() {
            return;
        }
        self.inner.unregister();
        // Hiding the HWND can report deactivation and visibility changes after
        // the GPUI window is gone.
        self.inner.state.callbacks.active_status_change.take();
        self.inner.state.callbacks.visibility_change.take();
        self.inner.state.callbacks.request_frame.take();
        self.inner.dialog_owner.close();
        unsafe { ShowWindowAsync(self.inner.hwnd, SW_HIDE).ok().log_err() };
        let this = self.inner.clone();
        let destruction = self.inner.executor.spawn(async move {
            this.dialog_owner.when_idle().await;
            if this.destroyed.get() {
                return;
            }
            // SAFETY: the owner thread still has a live HWND and no dialog is using it.
            unsafe {
                RevokeDragDrop(this.hwnd).log_err();
                DestroyWindow(this.hwnd).log_err();
            }
        });
        if let Some(platform) = self.inner.platform.upgrade() {
            platform.track_window_destruction(destruction);
        } else {
            destruction.detach();
        }
    }
}

impl PlatformWindow for WindowsWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.state.bounds()
    }

    fn is_maximized(&self) -> bool {
        self.state.is_maximized()
    }

    fn window_bounds(&self) -> WindowBounds {
        self.state.window_bounds()
    }

    /// get the logical size of the app's drawable area.
    ///
    /// Currently, GPUI uses the logical size of the app to handle mouse interactions (such as
    /// whether the mouse collides with other elements of GPUI).
    fn content_size(&self) -> Size<Pixels> {
        self.state.content_size()
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let hwnd = self.inner.hwnd;
        let bounds = gpui::bounds(self.bounds().origin, size).to_device_pixels(self.scale_factor());
        let rect = calculate_window_rect(bounds, &self.state.border_offset);

        self.inner
            .executor
            .spawn(async move {
                unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        bounds.origin.x.0,
                        bounds.origin.y.0,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOMOVE,
                    )
                    .context("unable to set window content size")
                    .log_err();
                }
            })
            .detach();
    }

    fn scale_factor(&self) -> f32 {
        self.state.scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        self.state.appearance.get()
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(self.state.display.get()))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        let scale_factor = self.scale_factor();
        let point = unsafe {
            let mut point: POINT = std::mem::zeroed();
            GetCursorPos(&mut point)
                .context("unable to get cursor position")
                .log_err();
            ScreenToClient(self.inner.hwnd, &mut point).ok().log_err();
            point
        };
        logical_point(point.x as f32, point.y as f32, scale_factor)
    }

    fn modifiers(&self) -> Modifiers {
        current_modifiers()
    }

    fn capslock(&self) -> Capslock {
        current_capslock()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.state.input_handler.set(Some(input_handler));
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.state.input_handler.take()
    }

    fn move_to(&mut self, origin: Point<Pixels>) {
        let this = self.inner.clone();
        let scale_factor = self.scale_factor();
        self.inner
            .executor
            .spawn(async move {
                let target_x = (origin.x.as_f32() * scale_factor).round() as i32;
                let target_y = (origin.y.as_f32() * scale_factor).round() as i32;
                unsafe {
                    let mut window_rect = RECT::default();
                    if GetWindowRect(this.hwnd, &mut window_rect)
                        .log_err()
                        .is_none()
                    {
                        return;
                    }
                    // `WM_MOVE` reports the client area but `SetWindowPos`
                    // places the window rect; see pitfalls 20.
                    let mut client_origin = POINT::default();
                    if !ClientToScreen(this.hwnd, &mut client_origin).as_bool() {
                        return;
                    }
                    let x = target_x - (client_origin.x - window_rect.left);
                    let y = target_y - (client_origin.y - window_rect.top);
                    SetWindowPos(
                        this.hwnd,
                        None,
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .log_err();
                }
            })
            .detach();
    }

    fn set_accepts_drags(&self, accepts: bool) {
        // Applied synchronously: a window opting out mid-gesture has to stop
        // being a destination before the next dragging event arrives.
        if self.inner.kind == WindowKind::Overlay {
            return;
        }
        unsafe {
            let _ = RevokeDragDrop(self.inner.hwnd);
        }
        if accepts {
            register_drag_drop(&self.inner).log_err();
        }
    }

    fn can_start_external_drag(&self) -> bool {
        true
    }

    fn start_external_drag(&self, payload: &ExternalDragPayload) -> bool {
        let data_object = match payload {
            ExternalDragPayload::Files(paths) => {
                if paths.entries().is_empty() {
                    log::warn!("start_external_drag declined: no paths");
                    return false;
                }
                file_drag_data_object(paths)
            }
            ExternalDragPayload::AppPrivate => private_drag_data_object(),
        };
        let Some(data_object) = data_object else {
            log::warn!("start_external_drag declined: failed to build data object");
            return false;
        };
        let use_default_cursors = matches!(payload, ExternalDragPayload::Files(_));
        let this = self.inner.clone();
        // `DoDragDrop` runs a modal loop until the drag ends, so it is deferred
        // out of the input dispatch that initiated it.
        self.inner
            .executor
            .spawn(async move {
                let drop_source: IDropSource = WindowsDragSource {
                    window: this.clone(),
                    use_default_cursors,
                }
                .into();
                this.state.last_drag_session_cursor.set(None);
                let mut effect = DROPEFFECT_NONE;
                let result = unsafe {
                    DoDragDrop(
                        &data_object,
                        &drop_source,
                        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
                        &mut effect,
                    )
                };
                log::info!("external drag session ended: {result:?}");
                this.dispatch_drag_input(PlatformInput::FileDrop(FileDropEvent::Ended));
            })
            .detach();
        true
    }

    fn prompt(
        &self,
        level: PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<Receiver<usize>> {
        let (mut done_tx, done_rx) = oneshot::channel();
        let msg = msg.to_string();
        let detail_string = detail.map(|detail| detail.to_string());
        let answers = answers.to_vec();
        let dialog = crate::dialog::show_dialog(
            Some(self.inner.dialog_owner.clone()),
            &self.inner.executor,
            move |handle| {
                unsafe {
                    let mut config = TASKDIALOGCONFIG::default();
                    config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as _;
                    config.hwndParent = handle;
                    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
                    let title;
                    let main_icon;
                    match level {
                        PromptLevel::Info => {
                            title = windows::core::w!("Info");
                            main_icon = TD_INFORMATION_ICON;
                        }
                        PromptLevel::Warning => {
                            title = windows::core::w!("Warning");
                            main_icon = TD_WARNING_ICON;
                        }
                        PromptLevel::Critical => {
                            title = windows::core::w!("Critical");
                            main_icon = TD_ERROR_ICON;
                        }
                    };
                    config.pszWindowTitle = title;
                    config.Anonymous1.pszMainIcon = main_icon;
                    let instruction = HSTRING::from(msg);
                    config.pszMainInstruction = PCWSTR::from_raw(instruction.as_ptr());
                    let hints_encoded;
                    if let Some(ref hints) = detail_string {
                        hints_encoded = HSTRING::from(hints);
                        config.pszContent = PCWSTR::from_raw(hints_encoded.as_ptr());
                    };
                    let mut button_id_map = Vec::with_capacity(answers.len());
                    let mut buttons = Vec::new();
                    let mut btn_encoded = Vec::new();
                    for (index, btn) in answers.iter().enumerate() {
                        let encoded = HSTRING::from(btn.label().as_ref());
                        let button_id = match btn {
                            PromptButton::Ok(_) => IDOK.0,
                            PromptButton::Cancel(_) => IDCANCEL.0,
                            // the first few low integer values are reserved for known buttons
                            // so for simplicity we just go backwards from -1
                            PromptButton::Other(_) => -(index as i32) - 1,
                        };
                        button_id_map.push(button_id);
                        buttons.push(TASKDIALOG_BUTTON {
                            nButtonID: button_id,
                            pszButtonText: PCWSTR::from_raw(encoded.as_ptr()),
                        });
                        btn_encoded.push(encoded);
                    }
                    config.cButtons = buttons.len() as _;
                    config.pButtons = buttons.as_ptr();

                    config.pfCallback = Some(crate::dialog::task_dialog_callback);
                    config.lpCallbackData = button_id_map.contains(&IDCANCEL.0) as isize;
                    let mut res = std::mem::zeroed();
                    TaskDialogIndirect(&config, Some(&mut res), None, None)
                        .context("unable to create task dialog")?;
                    Ok(button_id_map.iter().position(|&button_id| button_id == res))
                }
            },
        );
        self.inner
            .executor
            .spawn(async move {
                if let futures::future::Either::Left((result, _)) =
                    futures::future::select(dialog, done_tx.cancellation()).await
                    && let Some(Some(clicked)) = result
                        .context("native dialog thread stopped")
                        .and_then(|result| result)
                        .log_err()
                {
                    done_tx.send(clicked).ok();
                }
            })
            .detach();

        Some(done_rx)
    }

    fn activate(&self) {
        let hwnd = self.inner.hwnd;
        let this = self.inner.clone();
        self.inner
            .executor
            .spawn(async move {
                this.show_initially();

                unsafe {
                    // If the window is minimized, restore it.
                    if IsIconic(hwnd).as_bool() {
                        ShowWindowAsync(hwnd, SW_RESTORE).ok().log_err();
                    }

                    // Windows may deny activation. A launcher forwarding an open
                    // request can grant permission with AllowSetForegroundWindow.
                    let _ = SetForegroundWindow(hwnd);
                }
            })
            .detach();
    }

    fn request_attention(&self) {
        if self.is_active() {
            return;
        }

        let hwnd = self.inner.hwnd;
        self.inner
            .executor
            .spawn(async move {
                let info = FLASHWINFO {
                    cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                    hwnd,
                    dwFlags: FLASHW_ALL,
                    uCount: 1,
                    dwTimeout: 0,
                };
                unsafe { FlashWindowEx(&info).ok().log_err() };
            })
            .detach();
    }

    fn is_active(&self) -> bool {
        self.inner.hwnd == unsafe { GetActiveWindow() }
    }

    fn visibility(&self) -> WindowVisibility {
        self.inner.visibility()
    }

    fn is_hovered(&self) -> bool {
        self.state.hovered.get()
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.state.background_appearance.get()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        true
    }

    fn set_title(&mut self, title: &str) {
        unsafe { SetWindowTextW(self.inner.hwnd, &HSTRING::from(title)) }
            .inspect_err(|e| log::error!("Set title failed: {e}"))
            .ok();
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        self.state.background_appearance.set(background_appearance);
        let hwnd = self.inner.hwnd;
        let build_number = self.inner.windows_build_number;

        // using Dwm APIs for Mica and MicaAlt backdrops.
        // others follow the set_window_composition_attribute approach
        match background_appearance {
            WindowBackgroundAppearance::Opaque => {
                set_window_composition_attribute(hwnd, build_number, None, 0);
            }
            WindowBackgroundAppearance::Transparent => {
                set_window_composition_attribute(hwnd, build_number, None, 2);
            }
            WindowBackgroundAppearance::Blurred => {
                set_window_composition_attribute(hwnd, build_number, Some((0, 0, 0, 0)), 4);
            }
            WindowBackgroundAppearance::MicaBackdrop => {
                // DWMSBT_MAINWINDOW => MicaBase
                dwm_set_window_composition_attribute(hwnd, build_number, 2);
            }
            WindowBackgroundAppearance::MicaAltBackdrop => {
                // DWMSBT_TABBEDWINDOW => MicaAlt
                dwm_set_window_composition_attribute(hwnd, build_number, 4);
            }
        }
    }

    fn minimize(&self) {
        if self.state.pending_show.get().is_some() {
            self.state.pending_show.set(Some(SW_SHOWMINNOACTIVE));
            return;
        }
        let hwnd = self.inner.hwnd;
        self.inner
            .executor
            .spawn(async move {
                unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE).ok().log_err() };
            })
            .detach();
    }

    fn start_window_move(&self) {
        let hwnd = self.inner.hwnd;
        // `SC_MOVE` runs a modal loop until the button is released, so like
        // `start_external_drag` it is deferred out of the input dispatch.
        self.inner
            .executor
            .spawn(async move {
                unsafe {
                    ReleaseCapture().log_err();
                    SendMessageW(
                        hwnd,
                        WM_SYSCOMMAND,
                        Some(WPARAM((SC_MOVE | 0x0002) as usize)),
                        Some(LPARAM(GetMessagePos() as isize)),
                    );
                }
            })
            .detach();
    }

    fn zoom(&self) {
        unsafe {
            if IsWindowVisible(self.inner.hwnd).as_bool() {
                ShowWindowAsync(self.inner.hwnd, SW_MAXIMIZE).ok().log_err();
            } else if self.state.pending_show.get().is_some() {
                // Windows can't maximize a hidden window without showing it,
                // so maximize it when it is first shown.
                self.state.pending_show.set(Some(SW_SHOWMAXIMIZED));
            }
        }
    }

    fn toggle_fullscreen(&self) {
        self.inner.toggle_fullscreen();
    }

    fn is_fullscreen(&self) -> bool {
        self.state.is_fullscreen()
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.state.callbacks.request_frame.set(Some(callback));
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.state.callbacks.input.set(Some(callback));
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner
            .state
            .callbacks
            .active_status_change
            .set(Some(callback));
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.inner
            .state
            .last_visibility
            .set(Some(self.inner.visibility()));
        self.inner
            .state
            .callbacks
            .visibility_change
            .set(Some(callback));
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner
            .state
            .callbacks
            .hovered_status_change
            .set(Some(callback));
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.state.callbacks.resize.set(Some(callback));
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.state.callbacks.display_changed.set(Some(callback));
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.state.callbacks.moved.set(Some(callback));
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.state.callbacks.should_close.set(Some(callback));
    }

    fn on_move_loop_ended(&self, callback: Box<dyn FnMut()>) {
        self.state.callbacks.move_loop_ended.set(Some(callback));
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.state.callbacks.close.set(Some(callback));
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.inner
            .state
            .callbacks
            .hit_test_window_control
            .set(Some(callback));
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .appearance_changed
            .set(Some(callback));
    }

    fn draw(&self, scene: &Scene) {
        self.state
            .renderer
            .borrow_mut()
            .draw(scene, self.state.background_appearance.get())
            .log_err();
    }

    #[cfg(feature = "test-support")]
    fn render_to_image(&self, scene: &Scene) -> anyhow::Result<image::RgbaImage> {
        self.state
            .renderer
            .borrow_mut()
            .render_to_image(scene, self.state.background_appearance.get())
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.state.renderer.borrow().sprite_atlas()
    }

    fn textures(&self) -> Option<Arc<dyn PlatformTextures>> {
        self.state.renderer.borrow().textures()
    }

    fn get_raw_handle(&self) -> HWND {
        self.inner.hwnd
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.state.renderer.borrow().gpu_specs().log_err()
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let scale_factor = self.state.scale_factor.get();
        let caret_position = POINT {
            x: (bounds.origin.x.as_f32() * scale_factor) as i32,
            y: (bounds.origin.y.as_f32() * scale_factor) as i32
                + ((bounds.size.height.as_f32() * scale_factor) as i32 / 2),
        };

        self.inner
            .update_ime_position(self.inner.hwnd, caret_position);
    }

    fn show_window_menu(&self, position: Point<Pixels>) {
        let position = position.scale(self.scale_factor());
        let mut screen = POINT {
            x: position.x.as_f32().round() as i32,
            y: position.y.as_f32().round() as i32,
        };
        // SAFETY: The window is alive and screen is a writable client point.
        if unsafe { ClientToScreen(self.hwnd, &mut screen) }.as_bool() {
            let packed = (screen.y as u32) << 16 | screen.x as u16 as u32;
            self.request_window_menu(LPARAM(packed as isize));
        }
    }

    fn play_system_bell(&self) {
        // MB_OK: The sound specified as the Windows Default Beep sound.
        let _ = unsafe { MessageBeep(MB_OK) };
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let action_handler = A11yActionHandler(callbacks.action);
        let is_focused = unsafe { GetForegroundWindow() } == self.inner.hwnd;

        let adapter = accesskit_windows::Adapter::new(
            accesskit_windows::HWND(self.inner.hwnd.0),
            is_focused,
            action_handler,
        );

        let activation_handler = A11yActivationHandler {
            callback: callbacks.activation,
        };

        *self.state.a11y.adapter.borrow_mut() = Some(A11yAdapter {
            adapter,
            activation_handler,
        });
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        let events = self
            .state
            .a11y
            .with_adapter(|a11y| a11y.adapter.update_if_active(|| tree_update));
        // Release the adapter before raising events, because
        // `events.raise()` calls `UiaRaiseAutomationPropertyChangedEvent`
        // which may send a nested `WM_GETOBJECT` back into this window
        // procedure, re-entering `handle_wm_getobject` which also needs the adapter.
        if let Some(events) = events {
            events.raise();
        }
    }

    fn a11y_update_window_bounds(&self) {
        // Windows UIA handles window bounds tracking automatically.
    }
}

#[derive(Default)]
pub(crate) struct A11yState {
    adapter: RefCell<Option<A11yAdapter>>,
    pending_focus: Cell<Option<bool>>,
}

impl A11yState {
    pub(crate) fn with_adapter<T>(
        &self,
        f: impl FnOnce(&mut A11yAdapter) -> Option<T>,
    ) -> Option<T> {
        let result = self.adapter.borrow_mut().as_mut().and_then(f);
        self.flush_pending_focus();
        result
    }

    #[cfg(all(test, feature = "d3d11"))]
    pub(crate) fn hold_adapter(&self) -> impl Drop + '_ {
        let adapter = self.adapter.borrow_mut();
        gpui_util::defer(move || {
            drop(adapter);
            self.flush_pending_focus();
        })
    }

    fn flush_pending_focus(&self) {
        if let Some(focused) = self.pending_focus.take() {
            self.update_window_focus(focused);
        }
    }

    pub(crate) fn update_window_focus(&self, focused: bool) {
        // A nested message loop can run the activation task while AccessKit is still
        // building the tree. The outer borrow will apply the latest focus on return.
        let Ok(mut adapter) = self.adapter.try_borrow_mut() else {
            self.pending_focus.set(Some(focused));
            return;
        };
        let events = adapter
            .as_mut()
            .and_then(|a11y| a11y.adapter.update_window_focus_state(focused));
        drop(adapter);
        if let Some(events) = events {
            events.raise();
        }
    }
}

pub(crate) struct A11yAdapter {
    pub(crate) adapter: accesskit_windows::Adapter,
    pub(crate) activation_handler: A11yActivationHandler,
}

pub(crate) struct A11yActivationHandler {
    callback: Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>,
}

impl accesskit::ActivationHandler for A11yActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.callback)()
    }
}

struct A11yActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for A11yActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

// Per-app, so that two apps built on this gpui do not accept each other's
// private drags as empty file drops.
fn private_drag_format() -> Option<u16> {
    static FORMAT: OnceLock<Option<u16>> = OnceLock::new();
    *FORMAT.get_or_init(|| {
        let identity = std::env::current_exe()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "unknown".to_string());
        let name = HSTRING::from(format!("app.gpui.private-drag.{identity}"));
        let format = unsafe { RegisterClipboardFormatW(&name) };
        if format == 0 {
            log::error!(
                "unable to register the app-private drag clipboard format: {}",
                std::io::Error::last_os_error()
            );
            return None;
        }
        Some(format as u16)
    })
}

fn hglobal_format(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn is_private_drag(data_object: &IDataObject) -> bool {
    let Some(format) = private_drag_format() else {
        return false;
    };
    unsafe { data_object.QueryGetData(&hglobal_format(format)) == S_OK }
}

fn private_drag_data_object() -> Option<IDataObject> {
    // The payload is a placeholder; the format itself is the identification.
    let format = private_drag_format()?;
    Some(
        WindowsDragDataObject {
            formats: vec![(format, b"gpui".to_vec())],
        }
        .into(),
    )
}

fn file_drag_data_object(paths: &FileDragPaths) -> Option<IDataObject> {
    let mut names = Vec::new();
    for (path, _) in paths.entries() {
        let start = names.len();
        names.extend(dunce::simplified(path).as_os_str().encode_wide());
        // A nul inside a path would end the `CF_HDROP` list early.
        if names[start..].contains(&0) {
            names.truncate(start);
            continue;
        }
        names.push(0);
    }
    if names.is_empty() {
        return None;
    }
    names.push(0);

    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut bytes = Vec::with_capacity(std::mem::size_of::<DROPFILES>() + names.len() * 2);
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            (&header as *const DROPFILES).cast::<u8>(),
            std::mem::size_of::<DROPFILES>(),
        )
    });
    for unit in names {
        bytes.extend_from_slice(&unit.to_ne_bytes());
    }

    Some(
        WindowsDragDataObject {
            formats: vec![(CF_HDROP.0, bytes)],
        }
        .into(),
    )
}

#[implement(IDataObject)]
struct WindowsDragDataObject {
    formats: Vec<(u16, Vec<u8>)>,
}

impl WindowsDragDataObject {
    fn payload(&self, format: *const FORMATETC) -> Option<&[u8]> {
        let format = unsafe { format.as_ref() }?;
        if format.dwAspect != DVASPECT_CONTENT.0 || format.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return None;
        }
        self.formats
            .iter()
            .find(|(cf, _)| *cf == format.cfFormat)
            .map(|(_, bytes)| bytes.as_slice())
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for WindowsDragDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let bytes = self
            .payload(pformatetcin)
            .ok_or_else(|| windows::core::Error::from(DV_E_FORMATETC))?;
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let target = GlobalLock(hglobal);
            if target.is_null() {
                let _ = GlobalFree(Some(hglobal));
                return Err(windows::core::Error::from(E_OUTOFMEMORY));
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hglobal);
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(DV_E_FORMATETC))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if self.payload(pformatetc).is_some() {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if let Some(out) = unsafe { pformatetcout.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: windows::core::BOOL,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(windows::core::Error::from(E_NOTIMPL));
        }
        let formats = self
            .formats
            .iter()
            .map(|(format, _)| hglobal_format(*format))
            .collect::<Vec<_>>();
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: windows::core::Ref<'_, IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(windows::core::Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(windows::core::Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(windows::core::Error::from(OLE_E_ADVISENOTSUPPORTED))
    }
}

#[implement(IDropSource)]
struct WindowsDragSource {
    window: Rc<WindowsWindowInner>,
    use_default_cursors: bool,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for WindowsDragSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: windows::core::BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if !grfkeystate.contains(MK_LBUTTON) {
            return DRAGDROP_S_DROP;
        }
        self.window.emit_drag_session_moved();
        self.window.run_pending_foreground_tasks();
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        if self.use_default_cursors {
            DRAGDROP_S_USEDEFAULTCURSORS
        } else {
            // The app draws its own drag feedback, so OLE must not replace the
            // cursor with the drop-effect glyphs.
            S_OK
        }
    }
}

#[implement(IDropTarget)]
struct WindowsDragDropHandler(Rc<WindowsWindowInner>);

impl WindowsDragDropHandler {
    fn handle_drag_drop(&self, input: PlatformInput) {
        if let Some(mut func) = self.0.state.callbacks.input.take() {
            func(input);
            self.0.state.callbacks.input.set(Some(func));
        }
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for WindowsDragDropHandler_Impl {
    fn DragEnter(
        &self,
        pdataobj: windows::core::Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            let idata_obj = pdataobj.ok()?;
            let config = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut() as _,
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as _,
            };
            let cursor_position = POINT { x: pt.x, y: pt.y };
            // An app-private drag carries no paths, but the empty list still
            // has to reach the app to restore a suspended in-app drag.
            let has_files = idata_obj.QueryGetData(&config as _) == S_OK;
            if has_files || is_private_drag(idata_obj) {
                *pdweffect = DROPEFFECT_COPY;
                let mut paths = SmallVec::<[PathBuf; 2]>::new();
                if has_files {
                    let Some(mut idata) = idata_obj.GetData(&config as _).log_err() else {
                        return Ok(());
                    };
                    if idata.u.hGlobal.is_invalid() {
                        return Ok(());
                    }
                    let hdrop = HDROP(idata.u.hGlobal.0);
                    with_file_names(hdrop, |file_name| {
                        if let Some(path) = PathBuf::from_str(&file_name).log_err() {
                            paths.push(path);
                        }
                    });
                    ReleaseStgMedium(&mut idata);
                }
                let mut cursor_position = cursor_position;
                ScreenToClient(self.0.hwnd, &mut cursor_position)
                    .ok()
                    .log_err();
                let scale_factor = self.0.state.scale_factor.get();
                let input = PlatformInput::FileDrop(FileDropEvent::Entered {
                    position: logical_point(
                        cursor_position.x as f32,
                        cursor_position.y as f32,
                        scale_factor,
                    ),
                    paths: ExternalPaths(paths),
                });
                self.handle_drag_drop(input);
            } else {
                *pdweffect = DROPEFFECT_NONE;
            }
            self.0
                .drop_target_helper
                .DragEnter(self.0.hwnd, idata_obj, &cursor_position, *pdweffect)
                .log_err();
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let mut cursor_position = POINT { x: pt.x, y: pt.y };
        unsafe {
            *pdweffect = DROPEFFECT_COPY;
            self.0
                .drop_target_helper
                .DragOver(&cursor_position, *pdweffect)
                .log_err();
            ScreenToClient(self.0.hwnd, &mut cursor_position)
                .ok()
                .log_err();
        }
        let scale_factor = self.0.state.scale_factor.get();
        let input = PlatformInput::FileDrop(FileDropEvent::Pending {
            position: logical_point(
                cursor_position.x as f32,
                cursor_position.y as f32,
                scale_factor,
            ),
        });
        self.handle_drag_drop(input);

        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        unsafe {
            self.0.drop_target_helper.DragLeave().log_err();
        }
        let input = PlatformInput::FileDrop(FileDropEvent::Exited);
        self.handle_drag_drop(input);

        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: windows::core::Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let idata_obj = pdataobj.ok()?;
        let mut cursor_position = POINT { x: pt.x, y: pt.y };
        unsafe {
            *pdweffect = DROPEFFECT_COPY;
            self.0
                .drop_target_helper
                .Drop(idata_obj, &cursor_position, *pdweffect)
                .log_err();
            ScreenToClient(self.0.hwnd, &mut cursor_position)
                .ok()
                .log_err();
        }
        let scale_factor = self.0.state.scale_factor.get();
        let input = PlatformInput::FileDrop(FileDropEvent::Submit {
            position: logical_point(
                cursor_position.x as f32,
                cursor_position.y as f32,
                scale_factor,
            ),
        });
        self.handle_drag_drop(input);

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ClickState {
    button: Cell<MouseButton>,
    last_click: Cell<Instant>,
    last_position: Cell<Point<DevicePixels>>,
    double_click_spatial_tolerance_width: Cell<i32>,
    double_click_spatial_tolerance_height: Cell<i32>,
    double_click_interval: Cell<Duration>,
    pub(crate) current_count: Cell<usize>,
}

impl ClickState {
    pub(crate) fn new() -> Self {
        let double_click_spatial_tolerance_width = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) };
        let double_click_spatial_tolerance_height = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) };
        let double_click_interval = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);

        ClickState {
            button: Cell::new(MouseButton::Left),
            last_click: Cell::new(Instant::now()),
            last_position: Cell::new(Point::default()),
            double_click_spatial_tolerance_width: Cell::new(double_click_spatial_tolerance_width),
            double_click_spatial_tolerance_height: Cell::new(double_click_spatial_tolerance_height),
            double_click_interval: Cell::new(double_click_interval),
            current_count: Cell::new(0),
        }
    }

    /// update self and return the needed click count
    pub(crate) fn update(&self, button: MouseButton, new_position: Point<DevicePixels>) -> usize {
        if self.button.get() == button && self.is_double_click(new_position) {
            self.current_count.update(|it| it + 1);
        } else {
            self.current_count.set(1);
        }
        self.last_click.set(Instant::now());
        self.last_position.set(new_position);
        self.button.set(button);

        self.current_count.get()
    }

    pub(crate) fn system_update(&self, wparam: usize) {
        match wparam {
            // SPI_SETDOUBLECLKWIDTH
            29 => self
                .double_click_spatial_tolerance_width
                .set(unsafe { GetSystemMetrics(SM_CXDOUBLECLK) }),
            // SPI_SETDOUBLECLKHEIGHT
            30 => self
                .double_click_spatial_tolerance_height
                .set(unsafe { GetSystemMetrics(SM_CYDOUBLECLK) }),
            // SPI_SETDOUBLECLICKTIME
            32 => self
                .double_click_interval
                .set(Duration::from_millis(unsafe { GetDoubleClickTime() } as u64)),
            _ => {}
        }
    }

    #[inline]
    fn is_double_click(&self, new_position: Point<DevicePixels>) -> bool {
        let diff = self.last_position.get() - new_position;

        self.last_click.get().elapsed() < self.double_click_interval.get()
            && diff.x.0.abs() <= self.double_click_spatial_tolerance_width.get()
            && diff.y.0.abs() <= self.double_click_spatial_tolerance_height.get()
    }
}

/// Removed from a window's style to make it fullscreen.
const FRAME_STYLE: WINDOW_STYLE = WINDOW_STYLE(
    WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0,
);

/// Saved when a window becomes fullscreen and put back when it leaves.
const WINDOWED_STYLE: WINDOW_STYLE = WINDOW_STYLE(FRAME_STYLE.0 | WS_POPUP.0);

#[derive(Copy, Clone)]
struct StyleAndBounds {
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct WINDOWCOMPOSITIONATTRIBDATA {
    attrib: u32,
    pv_data: *mut std::ffi::c_void,
    cb_data: usize,
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

type Color = (u8, u8, u8, u8);

#[derive(Debug, Default, Clone)]
pub(crate) struct WindowBorderOffset {
    pub(crate) width_offset: Cell<i32>,
    pub(crate) height_offset: Cell<i32>,
    /// Distance from the window rect's top-left corner to the client area's, in device pixels.
    /// Without a system title bar only the visible DWM border remains above the client.
    pub(crate) left_offset: Cell<i32>,
    pub(crate) top_offset: Cell<i32>,
    caption_height: Cell<i32>,
}

impl WindowBorderOffset {
    fn set_top(&self, top: i32) {
        let delta = top - self.top_offset.replace(top);
        self.height_offset.set(self.height_offset.get() + delta);
    }

    pub(crate) fn new(
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        dpi: u32,
        hide_title_bar: bool,
    ) -> anyhow::Result<Self> {
        let mut frame = RECT::default();
        unsafe { AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi)? };
        let top = if hide_title_bar { 0 } else { -frame.top };
        let this = Self::default();
        this.left_offset.set(-frame.left);
        this.top_offset.set(top);
        this.width_offset.set(frame.right - frame.left);
        this.height_offset.set(top + frame.bottom);
        this.caption_height.set(-frame.top);
        Ok(this)
    }

    /// Recomputes the frame from the window's current styles at `dpi`.
    pub(crate) fn update(&self, hwnd: HWND, dpi: u32, hide_title_bar: bool) -> anyhow::Result<()> {
        let style = WINDOW_STYLE(get_window_long(hwnd, GWL_STYLE) as _);
        let ex_style = WINDOW_EX_STYLE(get_window_long(hwnd, GWL_EXSTYLE) as _);
        let new = Self::new(style, ex_style, dpi, hide_title_bar)?;
        if hide_title_bar && self.top_offset.get() > 0 {
            new.set_top(visible_frame_thickness(hwnd).unwrap_or(self.top_offset.get()));
        }
        self.left_offset.set(new.left_offset.get());
        self.top_offset.set(new.top_offset.get());
        self.width_offset.set(new.width_offset.get());
        self.height_offset.set(new.height_offset.get());
        self.caption_height.set(new.caption_height.get());
        Ok(())
    }

    pub(crate) fn caption_height(&self) -> i32 {
        self.caption_height.get()
    }

    /// Frame thickness on the left, top, right and bottom, in device pixels.
    pub(crate) fn sides(&self) -> (i32, i32, i32, i32) {
        let (width, height) = (self.width_offset.get(), self.height_offset.get());
        let left = self.left_offset.get().clamp(0, width.max(0));
        let top = self.top_offset.get().clamp(0, height.max(0));
        (left, top, width - left, height - top)
    }
}

const WINDOW_CLASS_NAME: PCWSTR = w!("Zed::Window");

fn register_window_class(icon_handle: HICON) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hIcon: icon_handle,
            lpszClassName: PCWSTR(WINDOW_CLASS_NAME.as_ptr()),
            style: CS_HREDRAW | CS_VREDRAW,
            hInstance: get_module_handle().into(),
            hbrBackground: unsafe { CreateSolidBrush(COLORREF(0x00000000)) },
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };
    });
}

unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let window_params = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let window_creation_context = window_params.lpCreateParams as *mut WindowCreateContext;
        let window_creation_context = unsafe { &mut *window_creation_context };
        return match WindowsWindowInner::new(window_creation_context, hwnd) {
            Ok(window_state) => {
                let weak = Box::new(Rc::downgrade(&window_state));
                unsafe { set_window_long(hwnd, GWLP_USERDATA, Box::into_raw(weak) as isize) };
                window_creation_context.inner = Some(Ok(window_state));
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            Err(error) => {
                window_creation_context.inner = Some(Err(error));
                LRESULT(0)
            }
        };
    }

    let ptr = get_window_long(hwnd, GWLP_USERDATA) as *mut Weak<WindowsWindowInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let inner = unsafe { &*ptr };
    let result = if let Some(inner) = inner.upgrade() {
        if msg == WM_NCDESTROY {
            inner.dialog_owner.close();
        }
        inner.handle_msg(hwnd, msg, wparam, lparam)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    };

    if msg == WM_NCDESTROY {
        unsafe { set_window_long(hwnd, GWLP_USERDATA, 0) };
        unsafe { drop(Box::from_raw(ptr)) };
    }

    result
}

pub(crate) fn window_from_hwnd(hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
    if hwnd.is_invalid() {
        return None;
    }

    let ptr = get_window_long(hwnd, GWLP_USERDATA) as *mut Weak<WindowsWindowInner>;
    if !ptr.is_null() {
        let inner = unsafe { &*ptr };
        inner.upgrade()
    } else {
        None
    }
}

fn get_module_handle() -> HMODULE {
    unsafe {
        let mut h_module = std::mem::zeroed();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::w!("ZedModule"),
            &mut h_module,
        )
        .expect("Unable to get module handle"); // this should never fail

        h_module
    }
}

fn register_drag_drop(window: &Rc<WindowsWindowInner>) -> Result<()> {
    let window_handle = window.hwnd;
    let handler = WindowsDragDropHandler(window.clone());
    // The lifetime of `IDropTarget` is handled by Windows, it won't release until
    // we call `RevokeDragDrop`.
    // So, it's safe to drop it here.
    let drag_drop_handler: IDropTarget = handler.into();
    unsafe {
        RegisterDragDrop(window_handle, &drag_drop_handler)
            .context("unable to register drag-drop event")?;
    }
    Ok(())
}

fn calculate_window_rect(bounds: Bounds<DevicePixels>, border_offset: &WindowBorderOffset) -> RECT {
    // NOTE:
    // The reason we're not using `AdjustWindowRectEx()` here is
    // that the size reported by this function is incorrect.
    // You can test it, and there are similar discussions online.
    // See: https://stackoverflow.com/questions/12423584/how-to-set-exact-client-size-for-overlapped-window-winapi
    //
    // So we manually calculate these values here.
    let mut rect = RECT {
        left: bounds.left().0,
        top: bounds.top().0,
        right: bounds.right().0,
        bottom: bounds.bottom().0,
    };
    let (left_offset, top_offset, right_offset, bottom_offset) = border_offset.sides();
    rect.left -= left_offset;
    rect.top -= top_offset;
    rect.right += right_offset;
    rect.bottom += bottom_offset;
    rect
}

fn calculate_client_rect(
    rect: RECT,
    border_offset: &WindowBorderOffset,
    scale_factor: f32,
) -> Bounds<Pixels> {
    let (left_offset, top_offset, right_offset, bottom_offset) = border_offset.sides();
    let left = rect.left + left_offset;
    let top = rect.top + top_offset;
    let right = rect.right - right_offset;
    let bottom = rect.bottom - bottom_offset;
    let physical_size = size(DevicePixels(right - left), DevicePixels(bottom - top));
    Bounds {
        origin: logical_point(left as f32, top as f32, scale_factor),
        size: physical_size.to_pixels(scale_factor),
    }
}

/// The client bounds a new window restores to, in device pixels.
fn restore_bounds(
    display: WindowsDisplay,
    requested: Bounds<Pixels>,
    honor_requested: bool,
) -> Bounds<DevicePixels> {
    // the bounds may be not inside the display
    let bounds = if honor_requested || display.check_given_bounds(requested) {
        requested
    } else {
        display.default_bounds()
    };
    // `bounds` is expressed in logical pixels for `display`, so it is converted
    // with that display's own scale factor, not the window's.
    bounds.to_device_pixels(display.scale_factor())
}

fn dwm_set_window_composition_attribute(hwnd: HWND, windows_build_number: u32, backdrop_type: u32) {
    // DWMWA_SYSTEMBACKDROP_TYPE is available only on version 22621 or later
    // using SetWindowCompositionAttributeType as a fallback
    if windows_build_number < 22621 {
        return;
    }

    unsafe {
        let result = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop_type as *const _ as *const _,
            std::mem::size_of_val(&backdrop_type) as u32,
        );

        if !result.is_ok() {
            return;
        }
    }
}

fn visible_frame_thickness(hwnd: HWND) -> Result<i32> {
    let mut thickness = 0u32;
    // SAFETY: The attribute writes a UINT into the supplied buffer.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
            (&raw mut thickness).cast(),
            std::mem::size_of_val(&thickness) as u32,
        )?;
    }
    Ok(thickness as i32)
}

/// Pop-ups are created as overlapped windows, which Windows 11 outlines with its window border.
fn hide_dwm_border(hwnd: HWND, windows_build_number: u32) {
    // DWMWA_BORDER_COLOR is available only on Windows 11 (build 22000) or later
    if windows_build_number < 22000 {
        return;
    }

    let color = DWMWA_COLOR_NONE;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &color as *const _ as *const _,
            std::mem::size_of_val(&color) as u32,
        )
        .log_err();
    }
}

fn set_window_composition_attribute(
    hwnd: HWND,
    windows_build_number: u32,
    color: Option<Color>,
    state: u32,
) {
    if windows_build_number < 17763 {
        return;
    }

    unsafe {
        type SetWindowCompositionAttributeType =
            unsafe extern "system" fn(HWND, *mut WINDOWCOMPOSITIONATTRIBDATA) -> BOOL;
        let module_name = PCSTR::from_raw(c"user32.dll".as_ptr() as *const u8);
        if let Some(user32) = GetModuleHandleA(module_name)
            .context("Unable to get user32.dll handle")
            .log_err()
        {
            let func_name = PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr() as *const u8);
            let Some(raw_set_window_composition_attribute) = GetProcAddress(user32, func_name)
            else {
                return;
            };
            let set_window_composition_attribute: SetWindowCompositionAttributeType =
                std::mem::transmute(raw_set_window_composition_attribute);
            let mut color = color.unwrap_or_default();
            let is_acrylic = state == 4;
            if is_acrylic && color.3 == 0 {
                color.3 = 1;
            }
            let accent = AccentPolicy {
                accent_state: state,
                accent_flags: if is_acrylic { 0 } else { 2 },
                gradient_color: (color.0 as u32)
                    | ((color.1 as u32) << 8)
                    | ((color.2 as u32) << 16)
                    | ((color.3 as u32) << 24),
                animation_id: 0,
            };
            let mut data = WINDOWCOMPOSITIONATTRIBDATA {
                attrib: 0x13,
                pv_data: &accent as *const _ as *mut _,
                cb_data: std::mem::size_of::<AccentPolicy>(),
            };
            let _ = set_window_composition_attribute(hwnd, &mut data as *mut _ as _);
        }
    }
}

// When the platform title bar is hidden, Windows may think that our application is meant to appear 'fullscreen'
// and will stop the taskbar from appearing on top of our window. Prevent this.
// https://devblogs.microsoft.com/oldnewthing/20250522-00/?p=111211
fn set_non_rude_hwnd(hwnd: HWND, non_rude: bool) {
    if non_rude {
        unsafe { SetPropW(hwnd, w!("NonRudeHWND"), Some(HANDLE(1 as _))) }.log_err();
    } else {
        unsafe { RemovePropW(hwnd, w!("NonRudeHWND")) }.log_err();
    }
}

/// Whether the window's contents can reach the screen: it's shown, not
/// minimized, and not cloaked by DWM, which hides windows on other virtual
/// desktops without changing their visible state.
pub(crate) fn is_window_presentable(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && !is_cloaked(hwnd) }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok_and(|()| cloaked != 0)
}

#[cfg(test)]
mod tests {
    use super::{ClickState, WindowBorderOffset, calculate_client_rect, calculate_window_rect};
    use gpui::{Bounds, DevicePixels, MouseButton, point, px, size};
    use std::{cell::Cell, time::Duration};

    #[cfg(feature = "d3d11")]
    fn with_custom_title_bar<T: 'static>(
        inspect: impl FnOnce(&gpui::Window, super::HWND, Bounds<DevicePixels>) -> T + 'static,
    ) -> anyhow::Result<Option<T>> {
        use gpui::{AppContext, Application, Empty, WindowBounds, WindowOptions};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use std::rc::Rc;
        use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::PostQuitMessage};

        let result = Rc::new(Cell::new(None));
        let headless = Rc::new(Cell::new(false));
        Application::with_platform(Rc::new(crate::WindowsPlatform::new(false)?)).run({
            let result = result.clone();
            let headless = headless.clone();
            move |cx| {
                if cx.graphical_environment().is_none() {
                    headless.set(true);
                    cx.quit();
                    return;
                }
                let bounds = Bounds::centered(None, size(px(400.), px(300.)), cx);
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    show: false,
                    ..Default::default()
                };
                let window = cx.open_window(options, move |window, cx| {
                    let RawWindowHandle::Win32(handle) =
                        HasWindowHandle::window_handle(window).unwrap().as_raw()
                    else {
                        unreachable!()
                    };
                    let hwnd = HWND(handle.hwnd.get() as _);
                    let requested = bounds.to_device_pixels(window.scale_factor());
                    result.set(Some(inspect(window, hwnd, requested)));
                    cx.new(|_| Empty)
                });
                cx.foreground_executor()
                    .spawn(async move {
                        let _ = window.await;
                        // SAFETY: This is the test's own UI thread.
                        unsafe { PostQuitMessage(0) };
                    })
                    .detach();
            }
        });
        if headless.get() {
            return Ok(None);
        }
        Ok(Some(result.take().expect("window did not open")))
    }

    #[cfg(feature = "d3d11")]
    #[test]
    fn custom_title_bar_keeps_the_client_below_the_visible_frame() -> anyhow::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowInfo, WINDOWINFO};
        if crate::util::windows_build_number() < 22000 {
            return Ok(());
        }
        let Some((info, thickness, requested)) = with_custom_title_bar(|_, hwnd, requested| {
            let mut info = WINDOWINFO {
                cbSize: std::mem::size_of::<WINDOWINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: The window is alive and info has the required size.
            unsafe { GetWindowInfo(hwnd, &mut info) }.unwrap();
            (
                info,
                super::visible_frame_thickness(hwnd).unwrap(),
                requested,
            )
        })?
        else {
            return Ok(());
        };
        assert_eq!(info.rcClient.top - info.rcWindow.top, thickness);
        assert_eq!(info.rcClient.top, requested.top().0);
        assert_eq!(info.rcClient.bottom, requested.bottom().0);
        Ok(())
    }

    #[cfg(feature = "d3d11")]
    #[test]
    fn custom_caption_requests_the_window_menu_at_the_release_point() -> anyhow::Result<()> {
        use crate::{HiLoWord, WM_GPUI_SHOW_WINDOW_MENU};
        use gpui::DispatchEventResult;
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{
                HTCAPTION, MSG, PM_REMOVE, PeekMessageW, SendMessageW, WM_NCRBUTTONDOWN,
                WM_NCRBUTTONUP,
            },
        };

        let Some((consumed, prevented, unhandled, explicit, expected)) =
            with_custom_title_bar(|window, hwnd, bounds| {
                let inner = super::window_from_hwnd(hwnd).unwrap();
                let request = || {
                    let mut msg = MSG::default();
                    // SAFETY: Inspect only this window's posted request, without entering a modal loop.
                    unsafe {
                        PeekMessageW(
                            &mut msg,
                            Some(hwnd),
                            WM_GPUI_SHOW_WINDOW_MENU,
                            WM_GPUI_SHOW_WINDOW_MENU,
                            PM_REMOVE,
                        )
                    }
                    .as_bool()
                    .then_some((
                        i32::from(msg.lParam.signed_loword()),
                        i32::from(msg.lParam.signed_hiword()),
                    ))
                };
                let click = |result: DispatchEventResult| {
                    inner
                        .state
                        .callbacks
                        .input
                        .set(Some(Box::new(move |_| result.clone())));
                    let caption = Some(WPARAM(HTCAPTION as usize));
                    // SAFETY: Both mouse messages carry coordinates, not pointers.
                    unsafe {
                        SendMessageW(hwnd, WM_NCRBUTTONDOWN, caption, Some(LPARAM(0x0010_fffc)));
                        SendMessageW(hwnd, WM_NCRBUTTONUP, caption, Some(LPARAM(0x0011_fffd)));
                    }
                    request()
                };
                let consumed = click(DispatchEventResult::default());
                let prevented = click(DispatchEventResult {
                    propagate: true,
                    default_prevented: true,
                });
                let unhandled = click(DispatchEventResult {
                    propagate: true,
                    default_prevented: false,
                });
                window.show_window_menu(point(px(32.), px(16.)));
                let offset = size(px(32.), px(16.)).to_device_pixels(window.scale_factor());
                let expected = (
                    bounds.origin.x.0 + offset.width.0,
                    bounds.origin.y.0 + offset.height.0,
                );
                (consumed, prevented, unhandled, request(), expected)
            })?
        else {
            return Ok(());
        };
        assert_eq!(consumed, None);
        assert_eq!(prevented, None);
        assert_eq!(unhandled, Some((-3, 17)));
        assert_eq!(explicit, Some(expected));
        Ok(())
    }

    fn border(width: i32, height: i32, left: i32, top: i32) -> WindowBorderOffset {
        WindowBorderOffset {
            width_offset: Cell::new(width),
            height_offset: Cell::new(height),
            left_offset: Cell::new(left),
            top_offset: Cell::new(top),
            caption_height: Cell::new(top),
        }
    }

    fn requested() -> Bounds<DevicePixels> {
        Bounds::new(
            point(DevicePixels(200), DevicePixels(150)),
            size(DevicePixels(360), DevicePixels(240)),
        )
    }

    #[test]
    fn test_frame_sides_follow_the_real_client_offset() {
        // System title bar: the caption is all above the client area.
        assert_eq!(border(16, 39, 8, 31).sides(), (8, 31, 8, 8));
        // Frameless: the client top stays at the window top, the whole frame height is below.
        assert_eq!(border(16, 8, 8, 0).sides(), (8, 0, 8, 8));
        // Offsets outside the frame are clamped instead of producing negative sides.
        assert_eq!(border(16, 8, 20, -3).sides(), (16, 0, 0, 8));
    }

    #[test]
    fn test_window_rect_keeps_the_requested_client_origin() {
        // (border, expected window rect as left, top, right, bottom)
        for (border, expected) in [
            (border(16, 39, 8, 31), (192, 119, 568, 398)),
            (border(16, 8, 8, 0), (192, 150, 568, 398)),
        ] {
            let rect = calculate_window_rect(requested(), &border);
            assert_eq!((rect.left, rect.top, rect.right, rect.bottom), expected);

            let client = calculate_client_rect(rect, &border, 1.0);
            assert_eq!(client.origin, point(px(200.), px(150.)));
            assert_eq!(client.size, size(px(360.), px(240.)));
        }
    }

    #[test]
    fn test_double_click_interval() {
        let state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            2
        );
        state
            .last_click
            .update(|it| it - Duration::from_millis(700));
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
    }

    #[test]
    fn test_double_click_spatial_tolerance() {
        let state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(-3), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(3))),
            2
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(3), DevicePixels(2))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(10), DevicePixels(0))),
            1
        );
    }
}
