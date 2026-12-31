"""Generate golden bytes from the supplied Marzban reference using synthetic inputs.
Run with TZ=UTC python tests/oracle.py /path/to/ref (Jinja2, PyYAML, jdatetime).
This stubs imports that would initialize the server or make network requests.
"""
import base64
import datetime
import importlib
import json
import math
import random
import secrets
import sys
import types
from enum import Enum
from pathlib import Path
from uuid import UUID

root = Path(sys.argv[1]).resolve()
fixtures = Path(__file__).resolve().parent / 'fixtures'


def module(name, **attrs):
    m = types.ModuleType(name)
    m.__dict__.update(attrs)
    sys.modules[name] = m
    return m


class Status(str, Enum):
    active = 'active'
    on_hold = 'on_hold'


class Protocol(str, Enum):
    VMess = 'vmess'
    VLESS = 'vless'
    Trojan = 'trojan'
    Shadowsocks = 'shadowsocks'


class Settings(dict):
    def model_dump(self):
        return dict(self)


def readable_size(n):
    if n <= 0:
        return '0 B'
    i = int(math.floor(math.log(n, 1024)))
    return f'{round(n / (1024**i), 2)} {("B", "KB", "MB", "GB", "TB", "PB", "EB")[i]}'


class Encoder(json.JSONEncoder):
    def default(self, obj):
        if isinstance(obj, UUID):
            return str(obj)
        return super().default(obj)


cfg = module('config',
    CUSTOM_TEMPLATES_DIRECTORY=str(root/'templates'),
    ACTIVE_STATUS_TEXT='Active', EXPIRED_STATUS_TEXT='Expired', LIMITED_STATUS_TEXT='Limited',
    DISABLED_STATUS_TEXT='Disabled', ONHOLD_STATUS_TEXT='On-Hold', EXTERNAL_CONFIG='',
    CLASH_SETTINGS_TEMPLATE='clash/settings.yml', CLASH_SUBSCRIPTION_TEMPLATE='clash/default.yml',
    MUX_TEMPLATE='mux/default.json', USER_AGENT_TEMPLATE='user_agent/default.json',
    GRPC_USER_AGENT_TEMPLATE='user_agent/grpc.json', SINGBOX_SETTINGS_TEMPLATE='singbox/settings.json',
    SINGBOX_SUBSCRIPTION_TEMPLATE='singbox/default.json', V2RAY_SETTINGS_TEMPLATE='v2ray/settings.json',
    V2RAY_SUBSCRIPTION_TEMPLATE='v2ray/default.json')
app = module('app', __path__=[str(root/'app')])
app.xray = module('app.xray')
module('app.models.user', UserStatus=Status)
module('app.utils.system', readable_size=readable_size, get_public_ip=lambda:'192.0.2.10', get_public_ipv6=lambda:'[2001:db8::10]')
module('app.utils.helpers', UUIDEncoder=Encoder, yml_uuid_representer=lambda d,v:d.represent_str(str(v)))
share = importlib.import_module('app.subscription.share')
templates = importlib.import_module('app.templates')
# Include the custom template directory and the unmodified upstream fallback.
templates.env.loader.searchpath[1] = str(root/'app/templates')
datetime_fixed = datetime.datetime(2026, 1, 10, 12)
class Clock(datetime.datetime):
    @classmethod
    def utcnow(cls): return datetime_fixed
share.dt=Clock
templates.env.globals['now'] = Clock.utcnow
random.seed(6)
secrets.token_hex = lambda _:'0123456789abcdef'


def inbound(protocol, network, tls='none', **extra):
    return dict(protocol=protocol, network=network, tls=tls, port=443, path='', sni=[], host=[], header_type='', **extra)


def host(remark, **extra):
    d=dict(remark=remark, address=['edge.example.test'], port=None, path=None, sni=[], host=[], alpn='', fingerprint='', tls=None, allowinsecure=False, mux_enable=False, fragment_setting=None, noise_setting=None, random_user_agent=False, use_sni_as_host=False)
    d.update(extra)
    return d


inbounds={
    'core-ws':inbound('vless','ws','tls',heartbeatPeriod=15),
    'core-raw':inbound('vless','raw','reality',pbk='synthetic-public-field',sid='a1b2',fp='chrome',spx='/example'),
    'core-xhttp':inbound('vless','xhttp','tls',mode='auto',scMaxEachPostBytes=10000,scStreamUpServerSecs='10-20',xmux={'maxConcurrency':4},noGRPCHeader=False),
    'upgrade':inbound('vless','httpupgrade'),
    'vmess-grpc':inbound('vmess','grpc','tls',multiMode=True),
    'trojan-h2':inbound('trojan','h2','tls'),
    'raw-ss':inbound('shadowsocks','tcp'),
}
hosts={
    'core-ws':[host('🇫🇮 فارسی: {USERNAME} / {DATA_LEFT}',sni=['name.example.test'],host=['headers.example.test'],path='/ws?ed=2048',alpn='h2,http/1.1',mux_enable=True), host('🇫🇮 فارسی: {USERNAME} / {DATA_LEFT}',path='/secondary')],
    'core-raw':[host('Reality {STATUS_TEXT} ({DAYS_LEFT}/{TIME_LEFT})',sni=['raw.example.test'],fragment_setting='1-5,1-2,1-9',noise_setting='rand:5-12,8-25')],
    'core-xhttp':[host('XHTTP',path='/example?q={TRANSPORT}',sni=['xhttp.example.test'])],
    'upgrade':[host('Upgrade {PROTOCOL}',path='/upgrade',sni=['upgrade.example.test'],use_sni_as_host=True)],
    'vmess-grpc':[host('VMess @ موقعیت',path='/test/Tun|TunMulti',sni=['grpc.example.test'])],
    'trojan-h2':[host('Trojan',path='/h2',sni=['tls.example.test'])],
    'raw-ss':[host('on',address=['{SERVER_IP}'])],
}
user=dict(username='sample_user', status='on_hold', used_traffic=1024**3, data_limit=3*1024**3, expire=None, on_hold_expire_duration=186401, data_limit_reset_strategy='month',
    proxies={'vless':{'id':'01234567-89ab-4def-8123-456789abcdef','flow':'xtls-rprx-vision'}, 'vmess':{'id':'11234567-89ab-4def-8123-456789abcdef'}, 'trojan':{'password':'placeholder:password &'}, 'shadowsocks':{'password':'placeholder-only','method':'chacha20-ietf-poly1305'}},
    inbounds={'vmess':['vmess-grpc'],'shadowsocks':['raw-ss'],'vless':['upgrade','core-xhttp','core-raw','core-ws'],'trojan':['trojan-h2']})
app.xray.config=types.SimpleNamespace(inbounds_by_tag=inbounds)
app.xray.hosts=hosts
settings=dict(status_texts={'on_hold':'On-Hold'}, server_ip='192.0.2.10', server_ipv6='[2001:db8::10]', external_config='', templates_dir='', clash_template='clash/default.yml', singbox_template='singbox/default.json', v2ray_template='v2ray/default.json', sub_page_template='subscription/index.html', home_page_template='home/index.html')
url='https://subscription.example.test/sub/placeholder-not-a-real-token'
(fixture_dir:=fixtures).mkdir(exist_ok=True)
(fixture_dir/'input.json').write_text(json.dumps(dict(user=user,settings=settings,inbounds=inbounds,hosts=hosts,url=url),ensure_ascii=False,indent=2)+'\n')
u=dict(user)
u['proxies']={Protocol(k):Settings(v) for k,v in u['proxies'].items()}
u['inbounds']={Protocol(k):v for k,v in u['inbounds'].items()}
u['status']=Status(u['status'])
for reverse in (False, True):
    for fmt in ('v2ray','clash','clash-meta','sing-box','v2ray-json','outline'):
        result=share.generate_subscription(types.SimpleNamespace(**u),fmt,fmt=='v2ray',reverse)
        (fixture_dir/(fmt+('.reverse' if reverse else ''))).write_bytes(result.encode())
links=base64.b64decode((fixture_dir/'v2ray').read_bytes()).decode().splitlines()
display=dict(u,links=links,subscription_url=url,data_limit_reset_strategy=types.SimpleNamespace(value=user['data_limit_reset_strategy']))
(fixture_dir/'page').write_bytes(templates.render_template(settings['sub_page_template'],{'user':display}).encode())
(fixture_dir/'home').write_bytes(templates.render_template(settings['home_page_template']).encode())
