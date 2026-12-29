//! Glue to the Windows service manager.

use anyhow::{Context, Result};
use rustbackup_core::{config::Config, engine::Engine, legacy, paths::Paths, SERVICE_NAME};
use std::ffi::{OsStr, OsString};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows_service::service::*;
use windows_service::service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_main, service_main);

pub fn dispatch() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_main).context("This command is for the Windows service manager")
}

fn state(current_state: ServiceState, exit: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state,
        controls_accepted: match current_state {
            ServiceState::Running => ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            _ => ServiceControlAccept::empty(),
        },
        exit_code: if exit == 0 { ServiceExitCode::Win32(0) } else { ServiceExitCode::ServiceSpecific(exit) },
        checkpoint: 0,
        wait_hint: Duration::from_secs(20),
        process_id: None,
    }
}

fn service_main(_: Vec<OsString>) {
    let engine: Arc<OnceLock<Arc<Engine>>> = Arc::default();
    let status: Arc<OnceLock<ServiceStatusHandle>> = Arc::default();
    let (e, s) = (engine.clone(), status.clone());
    let handler = move |c| match c {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(h) = s.get() {
                let _ = h.set_service_status(state(ServiceState::StopPending, 0));
            }
            if let Some(e) = e.get() {
                e.shutdown();
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else { return };
    let _ = status.set(handle);
    let code = match Engine::new(Paths::system()) {
        Ok(new) => {
            let _ = engine.set(new.clone());
            let _ = handle.set_service_status(state(ServiceState::Running, 0));
            u32::from(crate::serve(new).is_err())
        }
        Err(_) => 1,
    };
    let _ = handle.set_service_status(state(ServiceState::Stopped, code));
}

pub fn install() -> Result<()> {
    let m = ServiceManager::local_computer(
        None::<&OsStr>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context("Run this as administrator")?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: "rustbackup".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: std::env::current_exe()?,
        launch_arguments: vec!["service".into()],
        dependencies: vec![ServiceDependency::Service("LanmanWorkstation".into())],
        account_name: None,
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let s = m.create_service(&info, access).context("Registering the service")?;
    s.set_description("Encrypted backups that continue after an interruption.")?;
    s.set_delayed_auto_start(true)?;
    let restart = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    s.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(10), restart(60), restart(300)]),
    })?;
    s.start::<&OsStr>(&[]).context("Starting the service")?;
    println!("The service is installed and running.");
    Ok(())
}

/// The last step of the installer, for a new installation and for an update.
pub fn setup() -> Result<()> {
    let paths = Paths::system();
    if legacy::dir().is_dir() {
        if matches!(Config::load(&paths), Ok(None)) {
            // Without them the panel asks for the settings
            if let Err(e) = Engine::import_legacy(&paths, &legacy::dir()) {
                eprintln!("The settings of LaptopBackup were not imported: {e:#}");
            }
        }
        // rustbackup takes over. A job of the old task that runs right now is left to finish
        let _ =
            std::process::Command::new("schtasks.exe").args(["/Change", "/TN", "LaptopBackup", "/DISABLE"]).output();
    }
    let m = ServiceManager::local_computer(None::<&OsStr>, ServiceManagerAccess::CONNECT)?;
    match m.open_service(SERVICE_NAME, ServiceAccess::START | ServiceAccess::QUERY_STATUS) {
        Ok(s) => {
            if s.query_status()?.current_state != ServiceState::Running {
                s.start::<&OsStr>(&[]).context("Starting the service")?;
            }
            Ok(())
        }
        Err(_) => install(),
    }
}

pub fn uninstall() -> Result<()> {
    let m = ServiceManager::local_computer(None::<&OsStr>, ServiceManagerAccess::CONNECT)?;
    let access = ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS;
    let s =
        m.open_service(SERVICE_NAME, access).context("The service is not installed, or you are not administrator")?;
    if s.query_status()?.current_state != ServiceState::Stopped {
        let _ = s.stop();
        let until = Instant::now() + Duration::from_secs(30);
        while s.query_status()?.current_state != ServiceState::Stopped && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    s.delete()?;
    println!("The service was removed. Settings and backups were not touched.");
    Ok(())
}
