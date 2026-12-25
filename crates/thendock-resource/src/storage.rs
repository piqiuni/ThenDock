use serde::{Deserialize, Serialize};

use crate::{ResourceError, ResourceResult};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StorageProfile {
    pub name: String,
    pub images_per_day: u64,
    pub average_image_bytes: u64,
    pub index_bytes_per_day: u64,
    pub metadata_bytes_per_day: u64,
    pub backup_bytes_per_day: u64,
    pub other_bytes_per_day: u64,
    pub workdays_per_month: u32,
}

impl StorageProfile {
    /// Planning assumptions only; these values are not measured results.
    pub fn representative_weekday() -> Self {
        Self {
            name: "representative_weekday_synthetic".to_owned(),
            images_per_day: 480,
            average_image_bytes: 160_000,
            index_bytes_per_day: 10_000_000,
            metadata_bytes_per_day: 2_000_000,
            backup_bytes_per_day: 0,
            other_bytes_per_day: 2_000_000,
            workdays_per_month: 22,
        }
    }

    pub fn validate(&self) -> ResourceResult<()> {
        if self.name.trim().is_empty() {
            return Err(ResourceError::InvalidInput(
                "storage profile name cannot be empty".to_owned(),
            ));
        }
        if self.workdays_per_month == 0 {
            return Err(ResourceError::InvalidInput(
                "workdays_per_month must be positive".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn images_bytes_per_day(&self) -> Option<u64> {
        self.images_per_day.checked_mul(self.average_image_bytes)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageBreakdown {
    pub images_bytes: u64,
    pub index_bytes: u64,
    pub metadata_bytes: u64,
    pub backup_bytes: u64,
    pub other_bytes: u64,
}

impl StorageBreakdown {
    pub fn total_bytes(&self) -> Option<u64> {
        self.images_bytes
            .checked_add(self.index_bytes)?
            .checked_add(self.metadata_bytes)?
            .checked_add(self.backup_bytes)?
            .checked_add(self.other_bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonthlyStorageEstimate {
    pub profile_name: String,
    pub workdays_per_month: u32,
    pub daily: StorageBreakdown,
    pub monthly: StorageBreakdown,
    pub total_daily_bytes: u64,
    pub total_monthly_bytes: u64,
    pub budget_bytes: u64,
    pub within_budget: bool,
    pub headroom_bytes: u64,
    pub overage_bytes: u64,
}

pub fn estimate_monthly_storage(
    profile: &StorageProfile,
    budget_bytes: u64,
) -> ResourceResult<MonthlyStorageEstimate> {
    profile.validate()?;
    let images_bytes = profile.images_bytes_per_day().ok_or_else(|| {
        ResourceError::InvalidInput("image storage calculation overflowed u64".to_owned())
    })?;
    let daily = StorageBreakdown {
        images_bytes,
        index_bytes: profile.index_bytes_per_day,
        metadata_bytes: profile.metadata_bytes_per_day,
        backup_bytes: profile.backup_bytes_per_day,
        other_bytes: profile.other_bytes_per_day,
    };
    let total_daily_bytes = daily.total_bytes().ok_or_else(|| {
        ResourceError::InvalidInput("daily storage total overflowed u64".to_owned())
    })?;
    let scale = |value: u64| -> ResourceResult<u64> {
        value
            .checked_mul(u64::from(profile.workdays_per_month))
            .ok_or_else(|| {
                ResourceError::InvalidInput("monthly storage total overflowed u64".to_owned())
            })
    };
    let monthly = StorageBreakdown {
        images_bytes: scale(daily.images_bytes)?,
        index_bytes: scale(daily.index_bytes)?,
        metadata_bytes: scale(daily.metadata_bytes)?,
        backup_bytes: scale(daily.backup_bytes)?,
        other_bytes: scale(daily.other_bytes)?,
    };
    let total_monthly_bytes = monthly.total_bytes().ok_or_else(|| {
        ResourceError::InvalidInput("monthly storage total overflowed u64".to_owned())
    })?;
    let within_budget = total_monthly_bytes <= budget_bytes;
    Ok(MonthlyStorageEstimate {
        profile_name: profile.name.clone(),
        workdays_per_month: profile.workdays_per_month,
        daily,
        monthly,
        total_daily_bytes,
        total_monthly_bytes,
        budget_bytes,
        within_budget,
        headroom_bytes: budget_bytes.saturating_sub(total_monthly_bytes),
        overage_bytes: total_monthly_bytes.saturating_sub(budget_bytes),
    })
}
