use serde::Serialize;
use serde_json::Value;

use crate::{
    AvgLoadStats, BatteryStats, DiskStats, EmbeddedDisplayStats, NetworkStats, RamStats,
    SystemStats, TempStats, UPowerStats, VolumeStats, WeatherStats, CountdownStats,
    security::MicCameraStatus,
};

#[derive(Clone)]
pub enum ResourceUpdate {
    Ram(RamStats),
    Disk(DiskStats),
    Temperature(TempStats),
    Weather(WeatherStats),
    LoadAvg(AvgLoadStats),
    Volume(VolumeStats),
    Battery(BatteryStats),
    Network(NetworkStats),
    Display(EmbeddedDisplayStats),
    Upower(UPowerStats),
    Countdown(CountdownStats),
    Pipewire(MicCameraStatus),
    Custom { resource: String, warning: f64, icon: Option<String>, data: Value },
}

impl ResourceUpdate {
    pub fn resource_name(&self) -> &str {
        match self {
            Self::Ram(_) => "ram",
            Self::Disk(_) => "disk",
            Self::Temperature(_) => "temperature",
            Self::Weather(_) => "weather",
            Self::LoadAvg(_) => "loadavg",
            Self::Volume(_) => "volume",
            Self::Battery(_) => "battery",
            Self::Network(_) => "network",
            Self::Display(_) => "display",
            Self::Upower(_) => "bt-batteries",
            Self::Countdown(_) => "countdown",
            Self::Pipewire(_) => "pipewire",
            Self::Custom { resource, .. } => resource,
        }
    }

    pub fn apply(&self, stats: &mut SystemStats) {
        match self {
            Self::Ram(value) => stats.ram = Some(clone_resource(value)),
            Self::Disk(value) => stats.disk = Some(clone_resource(value)),
            Self::Temperature(value) => stats.temperature = Some(clone_resource(value)),
            Self::Weather(value) => stats.weather = Some(clone_resource(value)),
            Self::LoadAvg(value) => stats.loadavg = Some(clone_resource(value)),
            Self::Volume(value) => stats.volume = Some(clone_resource(value)),
            Self::Battery(value) => stats.battery = Some(clone_resource(value)),
            Self::Network(value) => stats.network = Some(clone_resource(value)),
            Self::Display(value) => stats.display = Some(clone_resource(value)),
            Self::Upower(value) => stats.bluetooth_batteries = Some(clone_resource(value)),
            Self::Countdown(value) => stats.countdown = if value.active { Some(clone_resource(value)) } else { None },
            Self::Pipewire(value) => stats.pipewire = Some(clone_resource(value)),
            Self::Custom { .. } => {}
        }
    }

    pub fn snapshot(stats: &SystemStats) -> Vec<ResourceUpdate> {
        let mut updates = Vec::new();
        if let Some(value) = &stats.ram { updates.push(ResourceUpdate::Ram(clone_resource(value))); }
        if let Some(value) = &stats.disk { updates.push(ResourceUpdate::Disk(clone_resource(value))); }
        if let Some(value) = &stats.temperature { updates.push(ResourceUpdate::Temperature(clone_resource(value))); }
        if let Some(value) = &stats.weather { updates.push(ResourceUpdate::Weather(clone_resource(value))); }
        if let Some(value) = &stats.loadavg { updates.push(ResourceUpdate::LoadAvg(clone_resource(value))); }
        if let Some(value) = &stats.volume { updates.push(ResourceUpdate::Volume(clone_resource(value))); }
        if let Some(value) = &stats.battery { updates.push(ResourceUpdate::Battery(clone_resource(value))); }
        if let Some(value) = &stats.network { updates.push(ResourceUpdate::Network(clone_resource(value))); }
        if let Some(value) = &stats.display { updates.push(ResourceUpdate::Display(clone_resource(value))); }
        if let Some(value) = &stats.bluetooth_batteries { updates.push(ResourceUpdate::Upower(clone_resource(value))); }
        if let Some(value) = &stats.countdown { updates.push(ResourceUpdate::Countdown(clone_resource(value))); }
        if let Some(value) = &stats.pipewire { updates.push(ResourceUpdate::Pipewire(clone_resource(value))); }
        updates
    }

    pub fn to_socket_message(&self) -> Option<String> {
        let (warning, icon, data) = match self {
            Self::Ram(value) => socket_fields(value),
            Self::Disk(value) => socket_fields(value),
            Self::Temperature(value) => socket_fields(value),
            Self::Weather(value) => socket_fields(value),
            Self::LoadAvg(value) => socket_fields(value),
            Self::Volume(value) => socket_fields(value),
            Self::Battery(value) => socket_fields(value),
            Self::Network(value) => socket_fields(value),
            Self::Display(value) => socket_fields(value),
            Self::Upower(value) => socket_fields(value),
            Self::Countdown(value) => socket_fields(value),
            Self::Pipewire(value) => {
                let warning = if value.mic_active.is_empty() && value.camera_active.is_empty() { 0.0 } else { 1.0 };
                (warning, String::new(), serde_json::to_value(value).unwrap_or(Value::Null))
            }
            Self::Custom { warning, icon, data, .. } => (*warning, icon.clone().unwrap_or_default(), data.clone()),
        };

        serde_json::to_string(&serde_json::json!({
            "resource": self.resource_name(),
            "warning": warning,
            "icon": icon,
            "data": data,
        })).ok()
    }
}

fn clone_resource<T: Serialize + Clone>(value: &T) -> T {
    value.clone()
}

fn socket_fields<T: Serialize>(value: &T) -> (f64, String, Value) {
    let data = serde_json::to_value(value).unwrap_or(Value::Null);
    let warning = data.get("warn")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let icon = data.get("icon")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (warning, icon, data)
}

impl From<RamStats> for ResourceUpdate { fn from(value: RamStats) -> Self { Self::Ram(value) } }
impl From<DiskStats> for ResourceUpdate { fn from(value: DiskStats) -> Self { Self::Disk(value) } }
impl From<TempStats> for ResourceUpdate { fn from(value: TempStats) -> Self { Self::Temperature(value) } }
impl From<WeatherStats> for ResourceUpdate { fn from(value: WeatherStats) -> Self { Self::Weather(value) } }
impl From<AvgLoadStats> for ResourceUpdate { fn from(value: AvgLoadStats) -> Self { Self::LoadAvg(value) } }
impl From<VolumeStats> for ResourceUpdate { fn from(value: VolumeStats) -> Self { Self::Volume(value) } }
impl From<BatteryStats> for ResourceUpdate { fn from(value: BatteryStats) -> Self { Self::Battery(value) } }
impl From<NetworkStats> for ResourceUpdate { fn from(value: NetworkStats) -> Self { Self::Network(value) } }
impl From<EmbeddedDisplayStats> for ResourceUpdate { fn from(value: EmbeddedDisplayStats) -> Self { Self::Display(value) } }
impl From<UPowerStats> for ResourceUpdate { fn from(value: UPowerStats) -> Self { Self::Upower(value) } }
impl From<CountdownStats> for ResourceUpdate { fn from(value: CountdownStats) -> Self { Self::Countdown(value) } }
