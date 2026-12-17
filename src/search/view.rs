use serde::{Deserialize, Serialize};
use ygo_core::{duel::Duel, types::CardId};

/// 查询层的场面。牌库顺序、随机状态、完整卡片与脚本状态由重放恢复，不在这里判等。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Scene {
    pub turn: i16,
    pub player: u8,
    pub phase: u16,
    pub lp: [i32; 2],
    pub chain: Vec<(u8, u32)>,
    pub deck: [usize; 2],
    pub extra: [usize; 2],
    /// [控制者, 区域, 区域下标, 表示, 卡号]。包含两边手牌、场上、墓地、除外。
    pub cards: Vec<[u32; 5]>,
    /// [所在卡的 cards 下标, 挂载下标, 卡号]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay: Vec<[u32; 3]>,
    /// [所在卡的 cards 下标, 指示物类型, 数量]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counters: Vec<[u32; 3]>,
}
impl Scene {
    pub(super) fn read(d: &Duel) -> Self {
        let [a, b] = &d.player;
        let mut s = Self {
            turn: d.infos.turn_id,
            player: d.infos.turn_player,
            phase: d.infos.phase,
            lp: [a.lp, b.lp],
            deck: [a.list_main.len(), b.list_main.len()],
            extra: [a.list_extra.len(), b.list_extra.len()],
            chain: d
                .core
                .current_chain
                .iter()
                .map(|c| {
                    (
                        c.triggering_player,
                        c.triggering_effect
                            .map_or(0, |e| d.card(e.get_handler(d)).data.code),
                    )
                })
                .collect(),
            cards: Vec::with_capacity(a.list_hand.len() + b.list_hand.len() + 12),
            overlay: vec![],
            counters: vec![],
        };
        for p in &d.player {
            for &id in p
                .list_hand
                .iter()
                .chain(p.list_mzone.iter().flatten())
                .chain(p.list_szone.iter().flatten())
                .chain(&p.list_grave)
                .chain(&p.list_remove)
            {
                s.push(d, id);
            }
        }
        s
    }
    fn push(&mut self, d: &Duel, id: CardId) {
        let c = d.card(id);
        let i = self.cards.len() as u32;
        self.cards.push([
            c.current.controler as u32,
            c.current.location as u32,
            c.current.sequence,
            c.current.position,
            c.data.code,
        ]);
        for (slot, &m) in c.xyz_materials.iter().enumerate() {
            self.overlay.push([i, slot as u32, d.card(m).data.code]);
        }
        for &(kind, [a, b]) in &c.counters {
            self.counters
                .push([i, kind as u32, u32::from(a) + u32::from(b)]);
        }
    }
}
/// 响应内部的消息批边界。offset 对应 Frame.events 中该批末尾的字节偏移。
pub(super) struct Changes {
    pub entries: Vec<(usize, Scene)>,
}
impl Changes {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    pub fn record(&mut self, d: &Duel, at: usize, parent: &Scene) {
        let last = self.entries.last().map_or(parent, |(_, s)| s);
        let s = Scene::read(d);
        if *last != s {
            self.entries.push((at, s));
        }
    }
    pub fn finish(&mut self, final_view: &Scene) {
        if self.entries.last().is_some_and(|(_, s)| s == final_view) {
            self.entries.pop();
        }
    }
}
