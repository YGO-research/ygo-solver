//! 目标只读取场面。命中时保留一条真实见证，查询不参与搜索排序或剪枝。
use super::{Result, Scene};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use ygo_core::constants::{
    LOCATION_GRAVE, LOCATION_HAND, LOCATION_MZONE, LOCATION_REMOVED, LOCATION_SZONE,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Need {
    pub seat: u8,
    pub zone: u32,
    pub code: u32,
    pub slot: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Goal {
    pub cards: Vec<Need>,
}

impl FromStr for Goal {
    type Err = Box<dyn std::error::Error>;
    fn from_str(text: &str) -> Result<Self> {
        let mut cards = vec![];
        for piece in text.split([',', '，', '+']) {
            let fields: Vec<_> = piece.trim().split(':').map(str::trim).collect();
            let need = match fields.as_slice() {
                [code] => Need {
                    seat: 0,
                    zone: LOCATION_MZONE,
                    code: code.parse()?,
                    slot: None,
                },
                [seat, zone, code] | [seat, zone, code, _] => Need {
                    seat: seat.parse()?,
                    zone: zone.parse()?,
                    code: code.parse()?,
                    slot: fields.get(3).map(|x| x.parse()).transpose()?,
                },
                _ => return Err(format!("组合格式错误 {piece}").into()),
            };
            if need.seat > 1
                || need.code == 0
                || !matches!(
                    need.zone,
                    LOCATION_HAND
                        | LOCATION_MZONE
                        | LOCATION_SZONE
                        | LOCATION_GRAVE
                        | LOCATION_REMOVED
                )
            {
                return Err(format!("席位、区域或卡号无效 {piece}").into());
            }
            cards.push(need);
        }
        Ok(Self { cards })
    }
}
impl Goal {
    pub fn matches(&self, scene: &Scene) -> bool {
        if self.cards.is_empty() || self.cards.len() > scene.cards.len() {
            return false;
        }
        // 先分配锁定格位的实例。同一张卡不能满足两个同名需求。
        let mut used = Vec::with_capacity(self.cards.len());
        for fixed in [true, false] {
            for n in self.cards.iter().filter(|n| n.slot.is_some() == fixed) {
                let Some((i, _)) = scene.cards.iter().enumerate().find(|(i, c)| {
                    c[4] == n.code
                        && c[0] == u32::from(n.seat)
                        && c[1] == n.zone
                        && n.slot.is_none_or(|j| j == c[2])
                        && !used.contains(i)
                }) else {
                    return false;
                };
                used.push(i);
            }
        }
        true
    }
}
