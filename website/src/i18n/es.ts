import type { Dictionary } from './en';

export const es: Dictionary = {
  meta: {
    title: 'Janusly — El operador de IA para tus workflows de negocio',
    description:
      'Diseña workflows con IA, ejecútalos sobre una cola durable en PostgreSQL, gobierna agentes externos por Remote MCP y recupera fallos con la evidencia adjunta.',
  },
  common: {
    languageSelect: 'Idioma',
    skipToContent: 'Ir al contenido',
    homeAria: 'Inicio de Janusly',
    primaryNav: 'Navegación principal',
    mobileNav: 'Navegación móvil',
    openMenu: 'Abrir menú',
    closeMenu: 'Cerrar menú',
    switchToDark: 'Cambiar a tema oscuro',
    switchToLight: 'Cambiar a tema claro',
    github: 'GitHub',
    requestAccess: 'Evaluar en local',
    seeProductTour: 'Explorar la consola',
    readDocs: 'Leer la documentación',
    talkToUs: 'Hablemos',
    copyCommand: 'Copiar comando',
    copiedCommand: 'Copiado',
  },
  nav: {
    why: 'Por qué Janusly',
    product: 'Producto',
    agents: 'Agentes',
    access: 'Acceso',
    faq: 'Preguntas',
    docs: 'Docs',
  },
  hero: {
    pill: 'Self-hosted · un binario Rust · PostgreSQL 18',
    titleBefore: 'El ',
    titleAccent: 'operador de IA',
    titleAfter: ' para tus workflows de negocio.',
    lede:
      'Janusly convierte la intención en un workflow revisable, detiene las escrituras sensibles en una bandeja de decisiones, gobierna agentes externos por Remote MCP y lleva los fallos a recuperación con la evidencia adjunta.',
    note: 'Un solo binario en Rust o imagen Docker. PostgreSQL 18. Supabase Auth para iniciar sesión en producción. Consola clara y oscura.',
    statusBadge: '1 decisión · 2 abiertos',
    screenshotAlt:
      'Bandeja de decisiones en el Inicio de Janusly: una aprobación de herramienta pendiente con el payload exacto, reloj límite y regla de segunda persona junto a los fallos por recuperar',
    caption:
      'Bandeja de decisiones sobre una organización de ejemplo: aprobaciones pendientes con la llamada exacta, fecha límite y fallos abiertos calculados desde ejecuciones reales.',
  },
  trust: {
    ariaLabel: 'Datos de la plataforma',
    binary: 'Un ejecutable en Rust',
    postgres: 'Cola durable en PostgreSQL 18',
    mcp: 'Remote MCP + OAuth',
    lanes: 'Carriles por actor y aprobaciones',
    metrics: 'Métricas Prometheus integradas',
  },
  why: {
    kicker: 'Por qué Janusly',
    title: 'Diseña, ejecuta, verifica y recupera en un solo lugar.',
    lede:
      'Autoría, ejecución, recuperación y gobierno de agentes comparten el mismo runtime: un fallo del martes se convierte en un cambio calificado el miércoles.',
    design: {
      title: 'Diseñar',
      body:
        'Describe el resultado. AI Studio compila un brief de intención en pasos legibles con límites claros de lectura, escritura y aprobación, probados en seco sin escrituras externas.',
      tag: 'Brief de intención -> prueba en seco',
    },
    run: {
      title: 'Ejecutar',
      body:
        'Cada paso es una fila en tu PostgreSQL. Arranques idempotentes, workers acotados, activación por LISTEN/NOTIFY y carriles por actor que muestran sistema, agentes y personas juntos.',
      tag: 'PostgreSQL 18 · carriles por actor',
    },
    recover: {
      title: 'Recuperar',
      body:
        'Los fallos se agrupan por causa raíz. Reintenta un paso, lanza una campaña sobre el grupo o valida un borrador de auto-healing en un fixture antes de tocar producción.',
      tag: 'Fixtures · sin escrituras',
    },
    operate: {
      title: 'Operar',
      body:
        'Llaves de escritura en tres niveles, aprobaciones de publicación por segunda persona, presupuestos de IA por workflow, circuit breaker global y métricas Prometheus listas para usar.',
      tag: 'Llaves de escritura · publicación gobernada',
    },
  },
  product: {
    kicker: 'Producto',
    title: 'Cada superficie que necesita un operador, desde un solo binario.',
    lede:
      'Filtra por etapa y amplía cualquier pantalla a 1440px reales. Cada vista proviene directamente del producto en ejecución.',
    filterAria: 'Filtrar pantallas del producto',
    filterStatus: '{filter}: {count} vistas visibles',
    filters: {
      all: 'Todas las vistas',
      runs: 'Ejecuciones y decisiones',
      recovery: 'Recuperación',
      builder: 'Builder e IA',
      agents: 'Agentes y gobierno',
    },
    zoomLabel: 'Ampliar',
    closeLightbox: 'Cerrar vista previa',
    screens: {
      lanes: {
        category: 'runs',
        route: '#/runs/1a6217e4',
        title: 'Carriles por actor y panel de decisión',
        caption:
          'Pasos del sistema, revisión multiagente y aprobaciones humanas en una sola línea de tiempo con la llamada exacta, plazo límite y atajos de teclado.',
        alt: 'Página de ejecución en Janusly: carriles por actor con Sistema, agentes de revisión y Personas junto al panel de aprobación en vivo',
      },
      recovery: {
        category: 'recovery',
        route: '#/recover',
        title: 'Recovery Center',
        caption:
          'Pasos fallidos agrupados por causa, reintento individual o por grupo, pruebas en Recovery Lab y propuestas supervisadas de auto-healing.',
        alt: 'Recovery Center de Janusly: cola de fallos agrupada por error de DNS con Sugerir solución, Replay en Lab y patrones de automatización',
      },
      studio: {
        category: 'builder',
        route: '#/ai-studio',
        title: 'AI Studio y Builder',
        caption:
          'Un brief de intención compilado en pasos propuestos sobre el lienzo con etiquetas de lectura/escritura, autoría y verificación de catálogo antes de aplicar.',
        alt: 'AI Studio de Janusly: pasos propuestos en el lienzo con distintivos de lectura, aprobación y escritura junto al panel de revisión',
      },
      publish: {
        category: 'agents',
        route: '#/publishRequests',
        title: 'Solicitudes de publicación',
        caption:
          'Los borradores creados por agentes detallan cada host externo, credencial, diff frente a producción y recibo de calificación antes de aprobarse.',
        alt: 'Solicitudes de publicación de Janusly: borrador pendiente de Claude Code con el host hooks.example.com, credencial refunds_token y diff estructural',
      },
      agentsAccess: {
        category: 'agents',
        route: '#/operations/agents',
        title: 'Agentes y acceso',
        caption:
          'Clientes MCP externos con permisos acotados, expiración y límites de tasa, matriz de llaves de escritura y herramientas que siempre esperan a una persona.',
        alt: 'Agentes y acceso en Janusly: clientes MCP para Claude Code, Codex y CI con matriz de llaves de escritura y políticas de aprobación',
      },
      activity: {
        category: 'runs',
        route: '#/runs',
        title: 'Línea de actividad',
        caption:
          'Ejecuciones y casos de recuperación en una sola tabla cronológica, cada uno con su estado actual y la siguiente acción directa.',
        alt: 'Actividad de Janusly: tabla cronológica de ejecuciones y casos de recuperación vinculados con estado y siguiente acción',
      },
    },
  },
  agents: {
    kicker: 'Agentes externos · Remote MCP',
    title: 'Gobierna Claude Code, Codex y Cursor sin entregar las llaves.',
    lede:
      'Un solo binario en Rust y PostgreSQL 18 gobiernan los agentes de código que tu equipo ya usa: Remote MCP con OAuth o tokens acotados, hooks --gate en vivo, escritura en tres llaves y sesiones observadas convertidas en borradores revisables.',
    cliLabel: 'Configura Remote MCP para Claude Code, Cursor y Codex (sin guardar tokens en disco)',
    cliCmd: 'janusly mcp install --target claude-code,cursor,codex --url https://your-host',
    cards: [
      {
        icon: 'lucide:key-round',
        title: 'Clientes MCP acotados y OAuth',
        body: 'Emite credenciales por agente para leer, proponer, probar o publicar con vencimiento, límite de tasa y rotación o revocación en un clic.',
      },
      {
        icon: 'lucide:shield-alert',
        title: 'Tres llaves de escritura y hooks --gate',
        body: 'Las escrituras externas solo corren cuando servidor, organización y agente coinciden, mientras los hooks --gate detienen herramientas sensibles en la bandeja de decisiones.',
      },
      {
        icon: 'lucide:git-branch',
        title: 'Sesiones observadas a borradores',
        body: 'Registra sesiones de Claude Code, Codex o Cursor en el mapa de actividad de agentes, rastrea sus ejecuciones y convierte llamadas MCP verificadas en borradores revisables.',
      },
      {
        icon: 'lucide:user-check',
        title: 'Publicación con segunda persona',
        body: 'Cada borrador de agente lista hosts externos, nombres de secretos, diff y fixtures aprobados para que otra persona decida con contexto completo.',
      },
    ],
  },
  access: {
    kicker: 'Licencia y evaluación',
    title: 'Evalúa Janusly en tu infraestructura.',
    body: 'Janusly tiene doble licencia: GNU AGPLv3 (AGPL-3.0-only) y licencia comercial / Enterprise Edition para organizaciones que requieran términos de despliegue propietarios o capacidades Enterprise Edition.',
    cta: 'Ver en GitHub',
    cardTitle: 'Ruta de evaluación',
    steps: [
      'Revisa el runtime en Rust, el esquema de PostgreSQL 18 y la suite de pruebas en GitHub.',
      'Ejecuta en local el recorrido de PagerDuty sin proveedores reales bajo GNU AGPLv3 antes de conectar credenciales.',
      'Contáctanos en GitHub si tu organización requiere una licencia comercial o Enterprise Edition.',
    ],
    verifyLabel: 'Recorrido local sin proveedores reales',
    verifyCmd: 'make frontend-install && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    kicker: 'Preguntas',
    title: 'Lo primero que preguntan los operadores.',
    lede: 'Huella de despliegue, custodia de datos, respaldos deterministas, gobierno de agentes externos e idiomas.',
    securityLink: 'Ver postura de seguridad',
    movingOffN8nLink: 'Migrar desde n8n 1.x',
    items: [
      {
        q: '¿Necesito Kubernetes?',
        a: 'No. Un ejecutable sirve la API, la app web, los workers y los bucles de mantenimiento. Necesita PostgreSQL 18 y, en producción, un proyecto de Supabase Auth para el inicio de sesión; WorkOS SSO es opcional y no lo reemplaza. Cada release incluye la construcción de una imagen de contenedor.',
      },
      {
        q: '¿Dónde viven mis datos?',
        a: 'El estado y la evidencia de los workflows viven en tu PostgreSQL, junto con los correos y roles de los miembros. Las cuentas con correo y contraseña viven en tu proyecto de Supabase Auth. Las integraciones y proveedores de IA configurados reciben los datos necesarios para sus llamadas. Las credenciales se cifran en reposo y se excluyen de listados, logs y errores; se usan en llamadas autorizadas al proveedor.',
      },
      {
        q: '¿Cómo gobierna Janusly agentes externos como Claude Code, Codex o Cursor?',
        a: 'Los agentes se conectan por Remote MCP con OAuth o tokens acotados a las capacidades que autorices. Las escrituras externas permanecen bloqueadas salvo que el servidor, la organización y el agente las habiliten, las herramientas sensibles esperan en la bandeja de decisiones y cada borrador pasa por una solicitud de publicación calificada.',
      },
      {
        q: '¿Qué pasa cuando el proveedor de IA se cae o se acaba el presupuesto?',
        a: 'Las llamadas de IA devuelven una respuesta de respaldo determinista ante indisponibilidad o falta de presupuesto. Ese respaldo no prueba que se logró el objetivo: las comprobaciones configuradas pueden rechazarlo o poner en cuarentena los pasos siguientes.',
      },
      {
        q: '¿Puede usar mis herramientas y servidores MCP actuales?',
        a: 'Sí. Janusly es cliente MCP saliente de tus herramientas y servidor Remote MCP que expone tus workflows, calificaciones y acciones de recuperación a los agentes que ya usas.',
      },
      {
        q: '¿Está disponible en español y en modo oscuro?',
        a: 'Sí. Tanto la consola del producto como este sitio se entregan en inglés y español con paridad completa de tema claro y oscuro.',
      },
    ],
  },
  waitlist: {
    kicker: 'Lista de espera v0.1',
    title: 'Recibe aviso cuando salga Janusly v0.1.',
    body: 'Un solo correo cuando el primer binario Rust y la imagen Docker self-hosted bajo AGPLv3 estén listos para evaluar en local.',
    emailLabel: 'Correo electrónico',
    emailPlaceholder: 'tu@empresa.com',
    crossPromo: 'También avísame cuando lance nuevas apps',
    privacy:
      'Solo usamos tu correo para novedades de Janusly y, si marcas la casilla, avisos de nuevas apps. Cada correo incluye un enlace para darte de baja.',
    submit: 'Unirme a la lista',
    submitting: 'Registrando…',
    invalidEmail: 'Ingresa un correo electrónico válido.',
    challengePending: 'Completa la verificación para continuar.',
    challengeError: 'No se pudo cargar la verificación. Recarga e intenta de nuevo, o sigue los releases por RSS.',
    unavailablePrefix: 'El registro por correo no está activo en esta compilación. Sigue los releases por ',
    unavailableLink: 'RSS',
    unavailableSuffix: '.',
    success: 'Ya estás en la lista. Revisa tu bandeja para confirmar tu correo.',
    errorGeneric: 'No se pudo completar el registro ahora. Intenta de nuevo en unos minutos.',
  },
  finalCta: {
    title: 'Empieza con un workflow cuyo resultado puedas verificar.',
    body: 'Revisa el recorrido sin proveedores reales y sus límites de evidencia antes de autorizar acciones sobre un servicio real.',
  },
  footer: {
    navAria: 'Navegación del pie de página',
    rights: '© 2026 Janusly · janusly.app',
    movingOffN8n: 'Migrar desde n8n 1.x',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Seguridad',
    contact: 'Contacto',
    rss: 'RSS',
  },
  movingOffN8n: {
    meta: {
      title: 'Migrar desde n8n 1.x — Janusly',
      description:
        'Evaluación self-hosted y checklist de migración factual para equipos que planifican antes del fin de vida de n8n 1.x el 31 de enero de 2027.',
    },
    kicker: 'Guía de migración self-hosted',
    title: 'Migrar desde n8n 1.x antes del 31 de enero de 2027.',
    lede:
      'n8n 1.x llega al fin de su ciclo de vida el 31 de enero de 2027. Si estás evaluando opciones self-hosted antes de saltar de versión mayor, aquí tienes qué cubre Janusly, qué cambia y qué no ofrece hoy.',
    checkedNote: 'Verificado el 21 de diciembre de 2026 contra la documentación de releases de n8n y la rama main de Janusly.',
    primaryCta: 'Evaluar en local',
    secondaryCta: 'Ver repositorio',
    timeline: {
      kicker: 'Qué cambia en n8n',
      title: 'Fechas clave y ruta de actualización.',
      items: [
        {
          date: '31 de enero de 2027',
          heading: 'Fin de vida de n8n 1.x',
          body: 'n8n 1.x deja de recibir actualizaciones después del 31 de enero de 2027.',
        },
        {
          date: '1.x -> 2.x -> 3.x',
          heading: 'Ruta obligatoria en dos pasos hacia 3.x',
          body: 'No existe salto directo de 1.x a 3.x; es necesario pasar primero por 2.x. n8n 2.x recibe parches de seguridad y correcciones críticas al menos hasta el 1 de diciembre de 2027.',
        },
        {
          date: 'n8n 3.x',
          heading: 'Actualización unidireccional y despliegue basado en Docker',
          body: 'Subir a n8n 3.x es unidireccional y el despliegue self-hosted pasa a basarse en Docker (se retiró la instalación por npm/npx; existe Helm chart 2.0 para Kubernetes).',
        },
      ],
      sourcesLabel: 'Referencias oficiales:',
      sources: [
        { label: 'Anuncio de n8n v3 estable', href: 'https://blog.n8n.io/n8n-v3-is-here/' },
        { label: 'Cambios incompatibles n8n 2.0', href: 'https://docs.n8n.io/2-0-breaking-changes/' },
        { label: 'Notas de versión de n8n', href: 'https://docs.n8n.io/release-notes/' },
        { label: 'Documentación self-hosted de n8n', href: 'https://docs.n8n.io/hosting/' },
      ],
    },
    comparison: {
      kicker: 'Comparativa self-hosted',
      title: 'Qué cambia a nivel operativo con Janusly.',
      headers: {
        area: 'Área',
        n8n: 'n8n 3.x (self-hosted)',
        janusly: 'Janusly',
      },
      rows: [
        {
          area: 'Huella de despliegue',
          n8n: 'Despliegue basado en Docker (sin npm/npx; Helm chart 2.0 para Kubernetes).',
          janusly: 'Un ejecutable en Rust o imagen Docker que sirve API, consola React, workers y mantenimiento. En producción, el inicio de sesión necesita Supabase Auth.',
        },
        {
          area: 'Cola durable y estado',
          n8n: 'Base de datos más modo cola con Redis para escalar múltiples workers.',
          janusly: 'Solo PostgreSQL 18: cola durable de pasos con activación por LISTEN/NOTIFY y respaldo por polling.',
        },
        {
          area: 'Agentes de código externos',
          n8n: 'Nodos y triggers MCP dentro de los workflows.',
          janusly: 'Remote MCP + OAuth, hooks --gate en vivo, llaves de escritura en tres niveles y Publish Requests con segunda persona.',
        },
        {
          area: 'Recuperación ante fallos',
          n8n: 'Historial de ejecuciones y reintento por ejecución.',
          janusly: 'Agrupación de fallos por causa raíz, reintento individual o por grupo y pruebas en Recovery Lab sin escrituras externas.',
        },
        {
          area: 'Observabilidad',
          n8n: 'Endpoint de métricas y configuración externa de telemetría.',
          janusly: 'Métricas Prometheus en un listener interno en loopback y logs JSON estructurados, integrados en el binario.',
        },
      ],
    },
    checklist: {
      kicker: 'Checklist de migración',
      title: 'Mapeo hacia las primitivas reales de Janusly.',
      lede: 'Cada identificador listado abajo se verifica contra el código Rust del runtime.',
      groups: [
        {
          title: 'Triggers',
          kind: 'executors',
          body: 'Reemplaza triggers de webhook, cron, correo, archivos, PagerDuty o eventos MCP con nodos nativos de Janusly.',
          primitives: [
            'webhook_received',
            'schedule',
            'pagerduty_incident',
            'email_received',
            'file_dropped',
            'mcp_server_event',
          ],
        },
        {
          title: 'Nodos de flujo, aprobación e IA',
          kind: 'executors',
          body: 'Reconstruye bifurcaciones, ciclos, llamadas HTTP, pausas humanas y llamadas LLM o MCP con ejecutores integrados.',
          primitives: [
            'http',
            'condition',
            'transform',
            'loop',
            'parallel_fork',
            'join',
            'approval',
            'human_form',
            'wait_until',
            'ai',
            'agent',
            'multi_agent',
            'mcp_tool',
          ],
        },
        {
          title: 'Integraciones vía nodo tool',
          kind: 'tools',
          body: 'Las acciones frecuentes de correo, Slack, GitHub, SQL, PDF, hojas y webhooks corren mediante el nodo tool.',
          primitives: [
            'email.send',
            'slack.post',
            'github.create_issue',
            'github.list_issues',
            'github.create_comment',
            'db.query.read',
            'db.query.write',
            'db.query.transaction',
            'pdf.generate',
            'sheet.append',
            'webhook.send',
          ],
        },
      ],
      credentialsTitle: 'Credenciales y secretos',
      credentialsBody:
        'Traslada tokens de API y credenciales de base de datos al vault cifrado por organización de Janusly o a la allowlist de variables de entorno controlada por el operador. Los valores nunca aparecen en listados, logs, auditoría ni errores.',
    },
    gaps: {
      kicker: 'Límites honestos',
      title: 'Qué no ofrece Janusly hoy.',
      items: [
        {
          title: 'Sin catálogo de 400+ conectores SaaS listos para usar',
          body: 'Janusly incluye un conjunto acotado de herramientas integradas. Los servicios fuera de ese conjunto se integran por el nodo http (con protección SSRF y DNS pinning) o un servidor mcp_tool externo.',
        },
        {
          title: 'Sin nodo genérico de código arbitrario JS o Python',
          body: 'Los workflows no ejecutan scripts libres de JavaScript o Python dentro de un nodo. Las condiciones y transformaciones usan la gramática acotada de Janusly en los nodos condition y transform.',
        },
        {
          title: 'Sin importador automático de JSON de n8n',
          body: 'No existe importación en un clic desde archivos JSON exportados de n8n. Los equipos migran flujo por flujo usando este checklist, AI Studio o borradores vía Remote MCP.',
        },
      ],
    },
    next: {
      title: 'Verifica Janusly en local antes de mover un flujo de producción.',
      body: 'Empieza con el recorrido de PagerDuty sin proveedores reales bajo AGPLv3, luego migra un flujo de bajo riesgo y valídalo en Recovery Lab sin escrituras.',
      backHome: 'Volver al inicio',
    },
  },
};
