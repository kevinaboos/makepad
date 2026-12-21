use crate::{
    //makepad_math::*,
    //event::{TouchState, VirtualKeyboardEvent},
    //animator::Ease,
    os::{
        //apple::apple_util::nsstring_to_string,
        apple::apple_sys::*,
        apple::tvos_app::get_tvos_app_global,
        apple::tvos_app::get_tvos_class_global,
        apple::tvos_app::TvosApp,
    },
};

pub fn define_tvos_app_delegate() -> *const Class {
    let superclass = class!(NSObject);
    let mut decl = ClassDecl::new("NSAppDelegate", superclass).unwrap();

    extern "C" fn did_finish_launching_with_options(
        _: &Object,
        _: Sel,
        _: ObjcId,
        _: ObjcId,
    ) -> BOOL {
        get_tvos_app_global().did_finish_launching_with_options();
        YES
    }

    // UIKit asks for this whenever it connects a scene, and it opts us in to scenes by itself,
    // so an app whose Info.plist has no scene manifest still gets a window.
    extern "C" fn configuration_for_connecting_scene_session(
        _: &Object,
        _: Sel,
        _: ObjcId,
        session: ObjcId,
        _: ObjcId,
    ) -> ObjcId {
        unsafe {
            let configuration: ObjcId = msg_send![session, configuration];
            let role: ObjcId = msg_send![session, role];
            let is_app_window: BOOL = msg_send![role, isEqualToString: UIWindowSceneSessionRoleApplication];
            if is_app_window == YES {
                let () = msg_send![configuration, setDelegateClass: get_tvos_class_global().scene_delegate];
            }
            configuration
        }
    }

    unsafe {
        decl.add_method(
            sel!(application: didFinishLaunchingWithOptions:),
            did_finish_launching_with_options
                as extern "C" fn(&Object, Sel, ObjcId, ObjcId) -> BOOL,
        );
        decl.add_method(
            sel!(application: configurationForConnectingSceneSession: options:),
            configuration_for_connecting_scene_session
                as extern "C" fn(&Object, Sel, ObjcId, ObjcId, ObjcId) -> ObjcId,
        );
    }

    return decl.register();
}

/// The delegate of the scene that holds our window. cargo-makepad's Info.plist names this class,
/// and tvOS remembers the name between launches, so it has to stay the same.
pub fn define_tvos_scene_delegate() -> *const Class {
    let mut decl = ClassDecl::new("MakepadSceneDelegate", class!(NSObject)).unwrap();

    extern "C" fn scene_will_connect(_: &Object, _: Sel, scene: ObjcId, _: ObjcId, _: ObjcId) {
        TvosApp::connect_scene(scene);
    }

    extern "C" fn scene_did_disconnect(_: &Object, _: Sel, scene: ObjcId) {
        TvosApp::disconnect_scene(scene);
    }

    unsafe {
        decl.add_method(
            sel!(scene: willConnectToSession: options:),
            scene_will_connect as extern "C" fn(&Object, Sel, ObjcId, ObjcId, ObjcId),
        );
        decl.add_method(
            sel!(sceneDidDisconnect:),
            scene_did_disconnect as extern "C" fn(&Object, Sel, ObjcId),
        );
        if let Some(protocol) = Protocol::get("UIWindowSceneDelegate") {
            decl.add_protocol(protocol);
        }
    }

    decl.register()
}

pub fn define_mtk_view() -> *const Class {
    let mut decl = ClassDecl::new("MakepadView", class!(MTKView)).unwrap();
    extern "C" fn yes(_: &Object, _: Sel) -> BOOL {
        YES
    }

    unsafe {
        decl.add_method(sel!(isOpaque), yes as extern "C" fn(&Object, Sel) -> BOOL);
    }

    return decl.register();
}

pub fn define_mtk_view_delegate() -> *const Class {
    let mut decl = ClassDecl::new("MakepadViewDlg", class!(NSObject)).unwrap();

    extern "C" fn draw_in_rect(_this: &Object, _: Sel, _: ObjcId) {
        TvosApp::draw_in_rect();
    }

    extern "C" fn draw_size_will_change(_this: &Object, _: Sel, _: ObjcId, _: ObjcId) {
        crate::log!("Draw size will change");
        TvosApp::draw_size_will_change();
    }
    unsafe {
        decl.add_method(
            sel!(drawInMTKView:),
            draw_in_rect as extern "C" fn(&Object, Sel, ObjcId),
        );
        decl.add_method(
            sel!(mtkView: drawableSizeWillChange:),
            draw_size_will_change as extern "C" fn(&Object, Sel, ObjcId, ObjcId),
        );
    }

    decl.add_ivar::<*mut c_void>("display_ptr");
    return decl.register();
}

pub fn define_tvos_timer_delegate() -> *const Class {
    extern "C" fn received_timer(_this: &Object, _: Sel, nstimer: ObjcId) {
        TvosApp::send_timer_received(nstimer);
    }

    extern "C" fn received_live_resize(_this: &Object, _: Sel, _nstimer: ObjcId) {
        TvosApp::send_paint_event();
    }

    let superclass = class!(NSObject);
    let mut decl = ClassDecl::new("TimerDelegate", superclass).unwrap();

    // Add callback methods
    unsafe {
        decl.add_method(
            sel!(receivedTimer:),
            received_timer as extern "C" fn(&Object, Sel, ObjcId),
        );
        decl.add_method(
            sel!(receivedLiveResize:),
            received_live_resize as extern "C" fn(&Object, Sel, ObjcId),
        );
    }

    return decl.register();
}
