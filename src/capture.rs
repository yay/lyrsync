#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturableProcess {
    pub audio_object_id: Option<u32>,
    pub pid: i32,
    pub name: String,
    pub bundle_id: Option<String>,
    pub is_running_output: bool,
}

impl CapturableProcess {
    pub fn display_label(&self) -> String {
        match self.bundle_id.as_deref() {
            Some(bundle_id) if !bundle_id.is_empty() => {
                format!("{} ({bundle_id}, pid {})", self.name, self.pid)
            }
            _ => format!("{} (pid {})", self.name, self.pid),
        }
    }

    pub fn is_capturable(&self) -> bool {
        self.is_running_output && self.audio_object_id.is_some()
    }

    pub fn status_label(&self) -> &'static str {
        if self.is_capturable() {
            "Active audio"
        } else {
            "Running"
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::CapturableProcess;
    use crate::wav_writer::{AsyncWavWriter, WavSampleSender, WavSpec};
    use anyhow::{Context, Result, anyhow};
    use cpal::{
        Data, Device, FromSample, I24, Sample, SampleFormat, Stream, SupportedStreamConfig, U24,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    };
    use objc2::{AnyThread, rc::Retained, runtime::NSObjectProtocol, sel};
    use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
    use objc2_core_audio::{
        AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
        AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap,
        AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
        AudioObjectPropertyAddress, CATapDescription, CATapMuteBehavior,
        kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
        kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
        kAudioEndPointDeviceIsPrivateKey, kAudioHardwarePropertyProcessObjectList,
        kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
        kAudioObjectSystemObject, kAudioProcessPropertyBundleID,
        kAudioProcessPropertyIsRunningOutput, kAudioProcessPropertyPID,
        kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey,
    };
    use objc2_core_foundation::{
        CFArray, CFDictionary, CFMutableDictionary, CFRetained, CFString, kCFAllocatorDefault,
        kCFTypeArrayCallBacks, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
    };
    use objc2_foundation::{NSArray, NSNumber, NSString};
    use std::{
        collections::HashMap,
        ffi::{CStr, c_void},
        mem::MaybeUninit,
        path::{Path, PathBuf},
        ptr::NonNull,
        thread,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    pub struct CaptureSession {
        stream: Option<Stream>,
        writer: AsyncWavWriter,
        _tap_device: ProcessTapDevice,
        output_path: PathBuf,
    }

    impl CaptureSession {
        pub fn start(process: &CapturableProcess, output_path: PathBuf) -> Result<Self> {
            if !process.is_capturable() {
                return Err(anyhow!(
                    "{} is running but not currently producing audio",
                    process.display_label()
                ));
            }

            let tap_device = ProcessTapDevice::create(process)?;
            let device = find_aggregate_device(&tap_device.aggregate_device_name)?;
            let config = select_input_config(&device)?;

            if config.sample_format().is_dsd() {
                return Err(anyhow!(
                    "DSD capture is not supported for WAV recording on this device"
                ));
            }

            // Preserve the aggregate device's runtime channel count and sample rate
            // instead of forcing a fixed export format here.
            let writer = AsyncWavWriter::create(
                output_path.clone(),
                WavSpec {
                    channels: config.channels(),
                    sample_rate: config.sample_rate(),
                },
            )
            .with_context(|| format!("failed to open {}", output_path.display()))?;

            let sender = writer.sender()?;
            let stream = build_capture_stream(&device, &config, sender).with_context(|| {
                format!(
                    "failed to start capture stream for {}",
                    process.display_label()
                )
            })?;

            Ok(Self {
                stream: Some(stream),
                writer,
                _tap_device: tap_device,
                output_path,
            })
        }

        pub fn output_path(&self) -> &Path {
            &self.output_path
        }

        pub fn stop(&mut self) -> Result<()> {
            self.stream.take();
            self.writer.finish()
        }
    }

    pub fn list_capturable_processes() -> Result<Vec<CapturableProcess>> {
        let mut processes_by_pid = list_running_apps()?
            .into_iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();

        for active_process in list_active_audio_processes()? {
            match processes_by_pid.get_mut(&active_process.pid) {
                Some(process) => merge_process(process, active_process),
                None => {
                    processes_by_pid.insert(active_process.pid, active_process);
                }
            }
        }

        let mut processes = processes_by_pid.into_values().collect::<Vec<_>>();
        processes.sort_by(|left, right| {
            right
                .is_capturable()
                .cmp(&left.is_capturable())
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.pid.cmp(&right.pid))
        });

        Ok(processes)
    }

    fn list_active_audio_processes() -> Result<Vec<CapturableProcess>> {
        let process_ids = get_object_id_list(
            kAudioObjectSystemObject as u32,
            kAudioHardwarePropertyProcessObjectList,
        )?;

        let mut processes_by_pid = HashMap::new();
        for process in process_ids.into_iter().filter_map(|audio_object_id| {
            let running_output =
                get_u32_property(audio_object_id, kAudioProcessPropertyIsRunningOutput)
                    .ok()
                    .unwrap_or_default()
                    != 0;
            if !running_output {
                return None;
            }

            let pid = get_u32_property(audio_object_id, kAudioProcessPropertyPID)
                .ok()
                .map(|pid| pid as i32)?;
            if pid <= 0 {
                return None;
            }

            let bundle_id = get_string_property(audio_object_id, kAudioProcessPropertyBundleID)
                .ok()
                .flatten();
            let name = get_string_property(audio_object_id, kAudioObjectPropertyName)
                .ok()
                .flatten()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| bundle_id.clone())
                .unwrap_or_else(|| format!("Process {pid}"));

            Some(CapturableProcess {
                audio_object_id: Some(audio_object_id),
                pid,
                name,
                bundle_id,
                is_running_output: true,
            })
        }) {
            match processes_by_pid.get_mut(&process.pid) {
                Some(existing) => merge_process(existing, process),
                None => {
                    processes_by_pid.insert(process.pid, process);
                }
            }
        }

        Ok(processes_by_pid.into_values().collect())
    }

    fn list_running_apps() -> Result<Vec<CapturableProcess>> {
        let workspace = NSWorkspace::sharedWorkspace();
        let apps = workspace.runningApplications();
        let mut processes = Vec::new();

        for app in apps.iter() {
            if app.isTerminated() {
                continue;
            }
            if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
                continue;
            }

            let pid = app.processIdentifier();
            if pid <= 0 {
                continue;
            }

            let bundle_id = app
                .bundleIdentifier()
                .map(|bundle_id| bundle_id.to_string())
                .filter(|bundle_id| !bundle_id.trim().is_empty());
            let name = app
                .localizedName()
                .map(|name| name.to_string())
                .filter(|name| !name.trim().is_empty())
                .or_else(|| bundle_id.clone())
                .unwrap_or_else(|| format!("Process {pid}"));

            processes.push(CapturableProcess {
                audio_object_id: None,
                pid,
                name,
                bundle_id,
                is_running_output: false,
            });
        }

        Ok(processes)
    }

    fn merge_process(target: &mut CapturableProcess, source: CapturableProcess) {
        if target.audio_object_id.is_none() {
            target.audio_object_id = source.audio_object_id;
        }
        target.is_running_output |= source.is_running_output;

        if target.bundle_id.is_none() {
            target.bundle_id = source.bundle_id.clone();
        }

        let target_is_fallback = is_fallback_process_name(&target.name, target.pid);
        let source_is_fallback = is_fallback_process_name(&source.name, source.pid);
        if target_is_fallback && !source_is_fallback {
            target.name = source.name;
        }
    }

    fn is_fallback_process_name(name: &str, pid: i32) -> bool {
        name == format!("Process {pid}")
    }

    struct ProcessTapDevice {
        tap_id: AudioObjectID,
        aggregate_device_id: AudioObjectID,
        aggregate_device_name: String,
    }

    impl ProcessTapDevice {
        fn create(process: &CapturableProcess) -> Result<Self> {
            let audio_object_id = process
                .audio_object_id
                .context("selected app is not currently producing audio")?;
            let unique_suffix = format!(
                "{}-{}",
                process.pid,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
            let aggregate_device_name = format!("lyrsync capture {unique_suffix}");
            let aggregate_device_uid = format!("dev.openai.lyrsync.capture.{unique_suffix}");

            let process_ids = NSArray::from_retained_slice(&[NSNumber::new_u32(audio_object_id)]);
            let tap_description = unsafe {
                CATapDescription::initStereoMixdownOfProcesses(
                    CATapDescription::alloc(),
                    process_ids.as_ref(),
                )
            };
            unsafe {
                tap_description.setPrivate(false);
                tap_description.setMuteBehavior(CATapMuteBehavior::Unmuted);
                if tap_description.respondsToSelector(sel!(setProcessRestoreEnabled:)) {
                    tap_description.setProcessRestoreEnabled(false);
                }
                tap_description.setName(&NSString::from_str(&aggregate_device_name));
            }

            let mut tap_id = MaybeUninit::<AudioObjectID>::uninit();
            let tap_status = unsafe {
                AudioHardwareCreateProcessTap(Some(tap_description.as_ref()), tap_id.as_mut_ptr())
            };
            check_status(tap_status, "AudioHardwareCreateProcessTap")?;
            let tap_id = unsafe { tap_id.assume_init() };

            let tap_uid = unsafe { tap_description.UUID().UUIDString().to_string() };
            let aggregate_properties = create_audio_aggregate_device_properties(
                &tap_uid,
                &aggregate_device_name,
                &aggregate_device_uid,
            );

            let mut aggregate_device_id = 0;
            let aggregate_status = unsafe {
                AudioHardwareCreateAggregateDevice(
                    aggregate_properties.as_ref(),
                    NonNull::from(&mut aggregate_device_id),
                )
            };
            if let Err(err) = check_status(aggregate_status, "AudioHardwareCreateAggregateDevice") {
                unsafe {
                    let _ = AudioHardwareDestroyProcessTap(tap_id);
                }
                return Err(err);
            }

            Ok(Self {
                tap_id,
                aggregate_device_id,
                aggregate_device_name,
            })
        }
    }

    impl Drop for ProcessTapDevice {
        fn drop(&mut self) {
            unsafe {
                let _ = AudioHardwareDestroyAggregateDevice(self.aggregate_device_id);
                let _ = AudioHardwareDestroyProcessTap(self.tap_id);
            }
        }
    }

    fn build_capture_stream(
        device: &Device,
        config: &SupportedStreamConfig,
        sender: WavSampleSender,
    ) -> Result<Stream> {
        let stream_config = config.config();
        let sample_format = config.sample_format();
        let err_fn = |err| eprintln!("capture stream error: {err}");

        let stream = device.build_input_stream_raw(
            &stream_config,
            sample_format,
            move |data, _| {
                let _ = queue_samples_from_data(data, &sender);
            },
            err_fn,
            None,
        )?;

        stream.play()?;
        Ok(stream)
    }

    fn queue_samples_from_data(data: &Data, sender: &WavSampleSender) -> Result<()> {
        match data.sample_format() {
            SampleFormat::I8 => queue_samples::<i8>(data, sender),
            SampleFormat::I16 => queue_samples::<i16>(data, sender),
            SampleFormat::I24 => queue_samples::<I24>(data, sender),
            SampleFormat::I32 => queue_samples::<i32>(data, sender),
            SampleFormat::I64 => queue_samples::<i64>(data, sender),
            SampleFormat::U8 => queue_samples::<u8>(data, sender),
            SampleFormat::U16 => queue_samples::<u16>(data, sender),
            SampleFormat::U24 => queue_samples::<U24>(data, sender),
            SampleFormat::U32 => queue_samples::<u32>(data, sender),
            SampleFormat::U64 => queue_samples::<u64>(data, sender),
            SampleFormat::F32 => queue_samples::<f32>(data, sender),
            SampleFormat::F64 => queue_samples::<f64>(data, sender),
            SampleFormat::DsdU8 | SampleFormat::DsdU16 | SampleFormat::DsdU32 => Ok(()),
            unsupported => Err(anyhow!("unsupported sample format {unsupported:?}")),
        }
    }

    fn queue_samples<T>(data: &Data, sender: &WavSampleSender) -> Result<()>
    where
        T: Sample + cpal::SizedSample,
        i16: FromSample<T>,
    {
        // WAV output is normalized to PCM 16-bit signed integer samples.
        let samples = data
            .as_slice::<T>()
            .context("cpal callback provided mismatched sample data")?
            .iter()
            .copied()
            .map(i16::from_sample)
            .collect::<Vec<_>>();
        sender.send(samples)
    }

    fn select_input_config(device: &Device) -> Result<SupportedStreamConfig> {
        if let Ok(config) = device.default_input_config() {
            return Ok(config);
        }

        let fallback = device
            .supported_input_configs()
            .context("failed to inspect input stream configurations")?
            .max_by(|left, right| left.cmp_default_heuristics(right))
            .map(|config| config.with_max_sample_rate())
            .context("selected aggregate device has no input stream configuration")?;

        Ok(fallback)
    }

    fn find_aggregate_device(aggregate_device_name: &str) -> Result<Device> {
        let host = cpal::default_host();
        for _ in 0..30 {
            let devices = host
                .devices()
                .context("failed to enumerate audio devices")?;
            for device in devices {
                if device
                    .description()
                    .ok()
                    .is_some_and(|description| description.name() == aggregate_device_name)
                {
                    return Ok(device);
                }
            }

            thread::sleep(Duration::from_millis(100));
        }

        Err(anyhow!(
            "timed out waiting for aggregate capture device {aggregate_device_name}"
        ))
    }

    fn get_object_id_list(object_id: AudioObjectID, selector: u32) -> Result<Vec<AudioObjectID>> {
        let property = property_address(selector);
        let mut size = 0_u32;
        let size_status = unsafe {
            AudioObjectGetPropertyDataSize(
                object_id,
                NonNull::from(&property),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
            )
        };
        check_status(size_status, "AudioObjectGetPropertyDataSize")?;

        let count = size as usize / std::mem::size_of::<AudioObjectID>();
        let mut values = vec![0; count];
        let data_status = unsafe {
            AudioObjectGetPropertyData(
                object_id,
                NonNull::from(&property),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(values.as_mut_ptr()).unwrap().cast(),
            )
        };
        check_status(data_status, "AudioObjectGetPropertyData")?;
        Ok(values)
    }

    fn get_u32_property(object_id: AudioObjectID, selector: u32) -> Result<u32> {
        let property = property_address(selector);
        let mut value = 0_u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                object_id,
                NonNull::from(&property),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast(),
            )
        };
        check_status(status, "AudioObjectGetPropertyData")?;
        Ok(value)
    }

    fn get_string_property(object_id: AudioObjectID, selector: u32) -> Result<Option<String>> {
        let property = property_address(selector);
        let mut cf_string_ref: *mut c_void = std::ptr::null_mut();
        let mut size = std::mem::size_of::<*mut c_void>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                object_id,
                NonNull::from(&property),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut cf_string_ref).cast(),
            )
        };
        check_status(status, "AudioObjectGetPropertyData")?;

        if cf_string_ref.is_null() {
            return Ok(None);
        }

        let ns_string = unsafe {
            Retained::retain(cf_string_ref as *mut NSString)
                .context("Core Audio returned an invalid string reference")?
        };
        Ok(Some(ns_string.to_string()))
    }

    fn property_address(selector: u32) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        }
    }

    fn check_status(status: i32, operation: &str) -> Result<()> {
        if status == 0 {
            return Ok(());
        }

        Err(anyhow!("{operation} failed with OSStatus {status}"))
    }

    fn create_audio_aggregate_device_properties(
        tap_uid: &str,
        aggregate_name: &str,
        aggregate_uid: &str,
    ) -> CFRetained<CFDictionary> {
        let tap_uid = NSString::from_str(tap_uid);
        let tap_entry = unsafe {
            let dict = CFMutableDictionary::new(
                kCFAllocatorDefault,
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
            .unwrap();

            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioSubTapUIDKey) as *const _ as *const c_void,
                &*tap_uid as *const _ as *const c_void,
            );
            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioSubTapDriftCompensationKey) as *const _ as *const c_void,
                &*NSNumber::new_bool(true) as *const _ as *const c_void,
            );

            dict
        };
        let taps = unsafe {
            let entries = [tap_entry];
            CFArray::new(
                kCFAllocatorDefault,
                entries.as_ptr() as *mut *const c_void,
                entries.len() as _,
                &kCFTypeArrayCallBacks,
            )
            .unwrap()
        };

        unsafe {
            let dict = CFMutableDictionary::new(
                kCFAllocatorDefault,
                5,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
            .unwrap();

            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioAggregateDeviceNameKey) as *const _ as *const c_void,
                &*CFString::from_str(aggregate_name) as *const _ as *const c_void,
            );
            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioAggregateDeviceUIDKey) as *const _ as *const c_void,
                &*CFString::from_str(aggregate_uid) as *const _ as *const c_void,
            );
            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioAggregateDeviceTapListKey) as *const _ as *const c_void,
                &*taps as *const _ as *const c_void,
            );
            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioAggregateDeviceTapAutoStartKey) as *const _ as *const c_void,
                &*NSNumber::new_bool(false) as *const _ as *const c_void,
            );
            CFMutableDictionary::set_value(
                Some(dict.as_ref()),
                &*to_cfstring(kAudioEndPointDeviceIsPrivateKey) as *const _ as *const c_void,
                &*NSNumber::new_bool(false) as *const _ as *const c_void,
            );

            CFRetained::cast_unchecked::<CFDictionary>(dict)
        }
    }

    fn to_cfstring(cstr: &'static CStr) -> CFRetained<CFString> {
        unsafe { CFString::with_c_string(None, cstr.as_ptr(), 0x0800_0100) }.unwrap()
    }

    pub fn default_output_filename(process: &CapturableProcess) -> String {
        let stem = sanitize_filename(&process.name);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        format!("{stem}-{timestamp}.wav")
    }

    fn sanitize_filename(value: &str) -> String {
        let sanitized = value
            .chars()
            .map(|ch| match ch {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => ch,
                _ => '_',
            })
            .collect::<String>();

        let sanitized = sanitized.trim_matches('_');
        if sanitized.is_empty() {
            "capture".to_string()
        } else {
            sanitized.to_string()
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::CapturableProcess;
    use anyhow::{Result, anyhow};
    use std::path::{Path, PathBuf};

    pub struct CaptureSession {
        output_path: PathBuf,
    }

    impl CaptureSession {
        pub fn start(_: &CapturableProcess, output_path: PathBuf) -> Result<Self> {
            Err(anyhow!("app audio capture is only supported on macOS"))
                .map(|_| Self { output_path })
        }

        pub fn output_path(&self) -> &Path {
            &self.output_path
        }

        pub fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    pub fn list_capturable_processes() -> Result<Vec<CapturableProcess>> {
        Err(anyhow!("app audio capture is only supported on macOS"))
    }

    pub fn default_output_filename(_: &CapturableProcess) -> String {
        "capture.wav".to_string()
    }
}

pub use imp::{CaptureSession, default_output_filename, list_capturable_processes};
