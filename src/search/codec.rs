//! 搜索库使用二进制帧，导出的 Checkpoint 使用 JSON。
use super::Result;
use crate::{Answer, Frame, Prompt, Zone};

const BINARY: u8 = 3;
pub(super) fn inline(b: &[u8]) -> bool {
    b.first() == Some(&BINARY)
}

fn part(out: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    out.extend(u32::try_from(data.len())?.to_le_bytes());
    out.extend(data);
    Ok(())
}

pub(super) fn encode(f: &Frame) -> Result<Vec<u8>> {
    let p = &f.prompt;
    let mut bytes = Vec::with_capacity(54 + p.request.len() + f.response.len() + f.events.len());
    let flags = p.seat | (u8::from(p.in_effect) << 1) | (u8::from(p.sum_target.is_some()) << 2);
    bytes.extend([BINARY, flags, u8::try_from(p.kind.len())?]);
    bytes.extend(p.kind.as_bytes());
    if let Some(n) = p.sum_target {
        bytes.extend(n.to_le_bytes());
    }
    part(&mut bytes, &p.request)?;
    part(&mut bytes, &f.response)?;
    // 固定形状且可直接从协议响应还原的回答只需一字节标签。
    match &f.answer {
        Answer::Pass => bytes.push(1),
        Answer::CancelOrFinish => bytes.push(2),
        Answer::YesNo(_) => bytes.push(3),
        Answer::Position(_) => bytes.push(4),
        Answer::Places(_) => bytes.push(5),
        Answer::Hand(_) => bytes.push(6),
        Answer::Sort(_) => bytes.push(7),
        Answer::CancelSort => bytes.push(8),
        Answer::DeclareCard(_) => bytes.push(9),
        _ => {
            bytes.push(0);
            part(&mut bytes, &serde_json::to_vec(&f.answer)?)?;
        }
    }
    bytes.extend_from_slice(&f.events);
    Ok(bytes)
}

fn take<'a>(v: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (part, tail) = v.split_at_checked(n).ok_or("不完整的回答记录")?;
    *v = tail;
    Ok(part)
}
fn bytes<'a>(v: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = u32::from_le_bytes(take(v, 4)?.try_into()?) as usize;
    take(v, n)
}
pub(super) fn decode(mut data: &[u8]) -> Result<Frame> {
    let head = take(&mut data, 3)?;
    if head[0] != BINARY || head[1] & !7 != 0 {
        return Err("回答版本或席位无效".into());
    }
    let kind = std::str::from_utf8(take(&mut data, head[2] as usize)?)?.to_owned();
    let sum_target = if head[1] & 4 != 0 {
        Some(i32::from_le_bytes(take(&mut data, 4)?.try_into()?))
    } else {
        None
    };
    let request = bytes(&mut data)?.to_vec();
    let response = bytes(&mut data)?.to_vec();
    let word = || -> Result<u32> { Ok(u32::from_le_bytes(response.as_slice().try_into()?)) };
    let answer = match take(&mut data, 1)?[0] {
        0 => serde_json::from_slice(bytes(&mut data)?)?,
        1 => Answer::Pass,
        2 => Answer::CancelOrFinish,
        3 => Answer::YesNo(word()? != 0),
        4 => Answer::Position(word()?),
        5 => Answer::Places(
            response
                .as_chunks::<3>()
                .0
                .iter()
                .map(|z| Zone {
                    seat: z[0],
                    location: z[1],
                    sequence: z[2],
                })
                .collect(),
        ),
        6 => Answer::Hand(u8::try_from(word()?)?),
        7 => Answer::Sort(response.clone()),
        8 => Answer::CancelSort,
        9 => Answer::DeclareCard(word()?),
        _ => return Err("未知的回答类型".into()),
    };
    if answer.encode() != response {
        return Err("回答类型与原始响应不一致".into());
    }
    Ok(Frame {
        prompt: Prompt {
            seat: head[1] & 1,
            kind,
            in_effect: head[1] & 2 != 0,
            sum_target,
            request,
        },
        answer,
        response,
        events: data.to_vec(),
    })
}
