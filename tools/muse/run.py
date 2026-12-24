"""musegadget の起動口。`musegadget run` と同じ動きに、音声の送信口（umayado_service）だけを足す。

起動の処理は SDK の cli をそのまま使い、作るサービスの種類だけを差し替える。
SDK が更新されて差し替えられなくなったら、音声の送信口なしの、もとの musegadget として動く。
"""

import functools
import inspect
import logging
import sys

from musegadget import cli, service

log = logging.getLogger("umayado")


def install() -> bool:
    try:
        from umayado_service import UmayadoService
        if "make_service" not in inspect.signature(service.run_service).parameters:
            raise RuntimeError("run_service has no make_service")

        def make(**kw):
            try:
                return UmayadoService(**kw)
            except Exception as e:
                log.warning("voice socket disabled: %s", e)
                return service.Service(**kw)

        service.run_service = functools.partial(service.run_service, make_service=make)
        return True
    except Exception as e:
        print(f"umayado: voice socket disabled: {e}", file=sys.stderr, flush=True)
        return False


if __name__ == "__main__":
    install()
    sys.exit(cli.main())
