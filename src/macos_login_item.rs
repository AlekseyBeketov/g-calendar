//! Login-at-startup service boundary for the macOS application.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginItemStatus {
    NotRegistered,
    Enabled,
    RequiresApproval,
    NotFound,
}

impl LoginItemStatus {
    pub const fn is_registered(self) -> bool {
        matches!(self, Self::Enabled | Self::RequiresApproval)
    }

    pub const fn requires_approval(self) -> bool {
        matches!(self, Self::RequiresApproval)
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::NotRegistered => "Запуск при входе выключен.",
            Self::Enabled => "Приложение будет запускаться при входе в систему.",
            Self::RequiresApproval => {
                "Разрешите запуск g-calendar в системных настройках → Основные → Объекты входа."
            }
            Self::NotFound => {
                "macOS не нашла приложение. Запустите g-calendar из папки Applications."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginItemError {
    Unsupported,
    OperatingSystem(i64),
}

pub trait LoginItemServicing {
    fn status(&self) -> Result<LoginItemStatus, LoginItemError>;
    fn set_enabled(&self, enabled: bool) -> Result<LoginItemStatus, LoginItemError>;
    fn open_settings(&self) -> Result<(), LoginItemError>;
}

/// No-op service used in synthetic sessions and on unsupported platforms.
#[derive(Clone, Copy, Debug, Default)]
pub struct DisabledLoginItemService;

impl LoginItemServicing for DisabledLoginItemService {
    fn status(&self) -> Result<LoginItemStatus, LoginItemError> {
        Err(LoginItemError::Unsupported)
    }

    fn set_enabled(&self, _enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
        Err(LoginItemError::Unsupported)
    }

    fn open_settings(&self) -> Result<(), LoginItemError> {
        Err(LoginItemError::Unsupported)
    }
}

#[cfg(target_vendor = "apple")]
mod apple {
    use super::{LoginItemError, LoginItemServicing, LoginItemStatus};
    use objc2::rc::Retained;
    use objc2::runtime::Bool;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSObject};
    use std::ptr;

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    /// Adapter around ServiceManagement's main-app login item.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct MacOSLoginItemService;

    impl LoginItemServicing for MacOSLoginItemService {
        fn status(&self) -> Result<LoginItemStatus, LoginItemError> {
            native_status(&main_app_service())
        }

        fn set_enabled(&self, enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
            let service = main_app_service();
            let status = native_status(&service)?;
            if (enabled && status.is_registered())
                || (!enabled && status == LoginItemStatus::NotRegistered)
            {
                return Ok(status);
            }

            let mut error: *mut NSError = ptr::null_mut();
            // SAFETY: SMAppService exposes these exact selectors and NSError**
            // signatures in the macOS 13+ SDK. `service` is a live retained
            // instance and the error out-pointer remains valid for the call.
            let changed: Bool = unsafe {
                if enabled {
                    msg_send![&*service, registerAndReturnError: &mut error]
                } else {
                    msg_send![&*service, unregisterAndReturnError: &mut error]
                }
            };
            if !changed.as_bool() {
                return Err(os_error(error));
            }
            native_status(&service)
        }

        fn open_settings(&self) -> Result<(), LoginItemError> {
            // SAFETY: This is the documented no-argument class method on
            // SMAppService, available on the app's macOS 13+ minimum target.
            let _: () = unsafe { msg_send![class!(SMAppService), openSystemSettingsLoginItems] };
            Ok(())
        }
    }

    fn main_app_service() -> Retained<NSObject> {
        // SAFETY: `mainAppService` returns a retained SMAppService instance.
        unsafe { msg_send![class!(SMAppService), mainAppService] }
    }

    fn native_status(service: &NSObject) -> Result<LoginItemStatus, LoginItemError> {
        // SAFETY: `status` is a readonly NSInteger property on SMAppService.
        let status: i64 = unsafe { msg_send![service, status] };
        match status {
            0 => Ok(LoginItemStatus::NotRegistered),
            1 => Ok(LoginItemStatus::Enabled),
            2 => Ok(LoginItemStatus::RequiresApproval),
            3 => Ok(LoginItemStatus::NotFound),
            other => Err(LoginItemError::OperatingSystem(other)),
        }
    }

    fn os_error(error: *mut NSError) -> LoginItemError {
        if error.is_null() {
            return LoginItemError::OperatingSystem(-1);
        }
        // SAFETY: ServiceManagement fills this NSError** before returning
        // false. We read only its stable numeric code within the autorelease
        // scope and do not retain or expose localized user/path data.
        let code = unsafe { (*error).code() };
        LoginItemError::OperatingSystem(code as i64)
    }
}

#[cfg(target_vendor = "apple")]
pub use apple::MacOSLoginItemService;

#[cfg(not(target_vendor = "apple"))]
pub type MacOSLoginItemService = DisabledLoginItemService;

#[cfg(test)]
mod tests {
    use super::{DisabledLoginItemService, LoginItemError, LoginItemServicing, LoginItemStatus};

    #[test]
    fn registration_state_and_approval_status_are_distinct() {
        assert!(!LoginItemStatus::NotRegistered.is_registered());
        assert!(LoginItemStatus::Enabled.is_registered());
        assert!(LoginItemStatus::RequiresApproval.is_registered());
        assert!(LoginItemStatus::RequiresApproval.requires_approval());
        assert!(!LoginItemStatus::Enabled.requires_approval());
    }

    #[test]
    fn disabled_adapter_never_claims_a_successful_system_change() {
        let service = DisabledLoginItemService;
        assert_eq!(service.status(), Err(LoginItemError::Unsupported));
        assert_eq!(service.set_enabled(true), Err(LoginItemError::Unsupported));
        assert_eq!(service.open_settings(), Err(LoginItemError::Unsupported));
    }
}
