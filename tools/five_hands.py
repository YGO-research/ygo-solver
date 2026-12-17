"""从固定版上游开局库抽取五副 40+15 牌组，固定起手。可另存无干扰、灰流丽、鲜花女男爵三组起局。"""
from compression import zstd
import argparse
import hashlib
import io
import json
from pathlib import Path
from urllib.request import urlopen


BOOK = Path(__file__).resolve().parents[1] / "data/books/match2.jsonl.zst"
BOOK_URL = ("https://raw.githubusercontent.com/tsoj/yugioh_AI/"
            "813acf98273949b6db3d60a19ba2fe801ca82f7a/books/match2.jsonl.zst")
BOOK_SHA256 = "9a3953c296d9fe837eeb913af16c634e3a985f9f4fa2ed0869e10a3273b545f1"

CASES = {
    "branded": (12, 0, [44362883,62962630,68468459,14558127,24224830]),
    "sky": (16, 0, [26077387,63166095,14558127,24224830,12580477]),
    "ryzeal": (25, 1, [8633261,35844557,14558127,10045474,24224830]),
    "sword": (53, 1, [20001443,93490856,14558127,10045474,24224830]),
    "salam": (68, 0, [26889158,52277807,14558127,10045474,52155219]),
}


def player(main, extra=()):
    return dict(main=main, extra=list(extra), lp=8000, opening=5, draw=1)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output",type=Path)
    parser.add_argument("--scenarios",type=Path,help="另存 5 × 3 份可直接 search 的独立起局")
    parser.add_argument("--download",action="store_true",help="从固定的上游版本读取开局库，不保存原库")
    opt=parser.parse_args()
    if opt.download:
        with urlopen(BOOK_URL, timeout=120) as response:
            book = response.read()
    elif BOOK.is_file():
        book = BOOK.read_bytes()
    else:
        parser.error("未找到 data/books/match2.jsonl.zst，可加 --download 从上游读取")
    if hashlib.sha256(book).hexdigest() != BOOK_SHA256:
        raise ValueError("公开开局库的版本不符")
    filler=[2964201,2971090,3797883,4035199,4179849,4392470,6631034,6740720,
            7562372,8353769,9540040,10538007,11250655,11714098,11761845,12146024]
    opponent=player([14558127]+(filler*3)[:39])
    worlds={}
    with zstd.open(io.BytesIO(book), "rb") as source:
        for number,row in enumerate(source,1):
            for name,(line,seat,hand) in CASES.items():
                if number!=line:
                    continue
                deck=json.loads(row)["decks"][seat]
                rest=deck["main"].copy()
                if len(rest)!=40 or len(deck["extra"])!=15:
                    raise ValueError(name)
                for code in hand:
                    rest.remove(code)
                worlds[name]=dict(seed=[1,2,3,4], flags=0x2e800,
                                  players=[player(hand+rest,deck["extra"]),opponent])
            if len(worlds)==len(CASES):
                break
    if len(worlds)!=5:
        raise ValueError("没有完整提取五副牌")
    if opt.scenarios is not None:
        if opt.output.exists():
            raise FileExistsError(opt.output)
        opt.scenarios.mkdir(parents=True,exist_ok=False)
        # 固定五副牌的 40+15、我方起手、种子与牌序。只改变对面的干扰来源。
        quiet=player([89631139]+opponent["main"][1:])
        baronne=dict(seat=1,location=4,sequence=2,position=1,code=84815190)
        for name,w in worlds.items():
            for label,rival,field in (("open",quiet,[]),("ash",opponent,[]),("field",quiet,[baronne])):
                case=dict(w,players=[w["players"][0],rival],field=field)
                with (opt.scenarios/f"{name}-{label}.json").open("x",encoding="utf8") as single:
                    json.dump(case,single,indent=2)
    with opt.output.open("x",encoding="utf8") as f:
        json.dump(worlds,f,indent=2)


if __name__=="__main__":
    main()
