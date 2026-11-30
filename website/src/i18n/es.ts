import type { Dictionary } from './en';

export const es: Dictionary = {
  meta: {
    title: 'Janusly — El operador de IA para tus workflows de negocio',
    description:
      'Convierte intención en un workflow revisable, comprueba resultados de negocio y recupera fallos con evidencia adjunta. Un ejecutable Go sobre PostgreSQL 18.',
  },
  common: {
    languageSelect: 'Idioma',
    switchToCode: 'EN',
    switchToLabel: 'Switch to English',
    skipToContent: 'Ir al contenido',
    homeAria: 'Inicio de Janusly',
    primaryNav: 'Navegación principal',
    openMenu: 'Abrir menú',
    closeMenu: 'Cerrar menú',
    github: 'GitHub',
    requestAccess: 'Solicitar acceso',
    compareSurfaces: 'Ver pantallas',
    seeProduct: 'Ver el producto',
    exploreWorkflows: 'Explorar workflows',
    readDocs: 'Leer la documentación',
    checkAccessTerms: 'Revisar condiciones',
  },
  nav: {
    workflows: 'Workflows',
    product: 'Producto',
    integrations: 'Integraciones',
    access: 'Acceso',
    faq: 'Preguntas',
    docs: 'Docs',
  },
  hero: {
    pillStrong: 'Self-hosted',
    pillRest: 'Un binario Go · PostgreSQL 18',
    title: 'El operador de IA para workflows de negocio.',
    lede:
      'Convierte intención en un workflow revisable, comprueba resultados reales y lleva cada fallo a recuperación gobernada.',
    screenshotAlt: 'Cola de recuperación de Janusly con dos fallos abiertos y uno seleccionado',
    facts: [
      { label: 'Runtime', value: 'Binario Go' },
      { label: 'Cola', value: 'Postgres 18' },
      { label: 'Telemetría', value: 'OpenTelemetry' },
    ],
  },
  workflows: {
    title: 'Workflows diseñados, ejecutados y recuperados juntos.',
    design: {
      title: 'Diseña workflows en AI Studio',
      body:
        'AI Studio compila briefs en grafos legibles con cada herramienta, credencial y aprobación antes de correr.',
      uiBadge: 'Brief en AI Studio',
      uiStatus: '0 llamadas IA',
      uiPrompt: 'Reconocer incidente crítico antes de 5m y verificar estado.',
      uiNodes: ['trigger.pagerduty', 'mcp.ack_incident', 'outcome.check'],
      uiMeta: '11 capacidades · 2 escrituras protegidas',
      uiAction: 'Revisar grafo',
    },
    run: {
      title: 'Ejecuta pasos en PostgreSQL 18',
      body:
        'Cada paso corre en PostgreSQL con arranques idempotentes, workers acotados y señales LISTEN/NOTIFY.',
      uiBadge: 'Cola durable',
      uiStatus: 'LISTEN/NOTIFY + polling',
      uiRows: [
        { step: 'fetch_incident', state: 'listo' },
        { step: 'ack_incident', state: 'en curso' },
        { step: 'verify_state', state: 'en cola' },
      ],
      uiMeta: 'Runtime único Go · pools aislados',
    },
    recover: {
      title: 'Corrige fallos en Recovery Center',
      body:
        'Los fallos agrupados se reintentan o validan en fixtures sin escrituras externas.',
      uiBadge: 'Cola de recuperación',
      uiStatus: 'Escrituras suprimidas',
      uiCluster: 'notify_owner · Garantía PagerDuty',
      uiCheck: 'Validado en fixture antes del rollout',
      uiMeta: 'Las comprobaciones verifican estado',
    },
    operate: {
      title: 'Topes de gasto y OpenTelemetry',
      body:
        'Aplica topes de IA, activa el circuit breaker global y sirve OpenTelemetry en localhost 9464.',
      uiBadge: 'Controles de operación',
      uiStatus: 'Activo',
      uiRows: [
        { control: 'Respaldo de presupuesto', value: 'Determinista' },
        { control: 'Circuit breaker', value: 'Listo' },
        { control: 'Endpoint OTel', value: '127.0.0.1:9464' },
      ],
      uiMeta: 'La telemetría nunca bloquea runs',
    },
  },
  product: {
    title: 'Superficies del producto.',
    tabsAria: 'Superficies del producto',
    screens: {
      recovery: {
        id: 'recovery',
        title: 'Recovery',
        summary:
          'Pasos fallidos agrupados por causa raíz junto con campañas de reintento y propuestas validadas.',
        alt: 'Recovery Center de Janusly: cola de fallos con propuestas de automatización abiertas',
      },
      studio: {
        id: 'studio',
        title: 'AI Studio',
        summary:
          'Briefs compilados en enlaces explícitos de nodos, credenciales por organización y aprobaciones.',
        alt: 'AI Studio de Janusly: brief de intención compilado y propuesta de workflow',
      },
      home: {
        id: 'home',
        title: 'Inicio',
        summary:
          'Postura de resultados, la caída abierta más larga y siguientes acciones calculadas desde tus runs.',
        alt: 'Inicio de Janusly: anillo de postura de resultados y siguientes acciones',
      },
    },
  },
  integrations: {
    title: 'Integraciones para agentes MCP y herramientas ops.',
    highlight:
      'Janusly conecta <strong>agentes MCP</strong> con herramientas reales, enlazando credenciales antes de escribir y comprobando resultados.',
    diagramAlt:
      'Hub MCP de Janusly conectando PostgreSQL, PagerDuty, GitHub, Slack, Anthropic, Claude Code, Codex y OpenTelemetry.',
    diagramAriaLabel: 'Dependencias de runtime e integraciones MCP soportadas',
    note: 'Cliente y servidor MCP · HTTP con protección SSRF',
  },
  access: {
    title: 'Acceso para evaluar Janusly en tu infraestructura.',
    body:
      'Revisa primero el código, pruebas y recorrido PagerDuty sin proveedores. La evaluación o despliegue requiere permiso previo por escrito.',
    cta: 'Solicitar acceso',
    specTitle: 'Límites de runtime y evaluación',
    specs: [
      { key: 'Ejecutable', value: 'cmd/api -> janusly (:3001)' },
      { key: 'Estado', value: 'Esquema base PostgreSQL 18' },
      { key: 'Métricas', value: '127.0.0.1:9464 (OpenTelemetry)' },
      { key: 'Secretos', value: 'Cifrados en reposo, omitidos de logs' },
      { key: 'Recorrido', value: 'Garantía PagerDuty sin proveedores' },
      { key: 'Licencia', value: 'Requiere permiso previo por escrito' },
    ],
    verifyLabel: 'Carril de verificación local',
    verifyCmd: 'make db-up && make test && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    title: 'Preguntas que los operadores hacen primero.',
    lead: 'Dependencias del runtime, custodia de datos, respaldo determinista y protocolos.',
    stackLabel: 'Stack principal del runtime',
    stack: [
      { icon: 'go', name: 'Runtime Go', role: 'API, UI y workers' },
      { icon: 'postgres', name: 'PostgreSQL 18', role: 'Cola y estado' },
      { icon: 'docker', name: 'Contenedor', role: 'Release binario' },
      { icon: 'openapi', name: 'OpenAPI', role: 'Esquema de contrato' },
    ],
    items: [
      {
        q: '¿Janusly necesita Kubernetes?',
        a: 'No. Un binario Go sirve API, UI y workers sobre PostgreSQL 18.',
      },
      {
        q: '¿Dónde vive el estado de los workflows?',
        a: 'El estado vive en tu PostgreSQL; secretos cifrados y ocultos en logs.',
      },
      {
        q: '¿Cómo operan los workflows sin IA o presupuesto?',
        a: 'Las llamadas devuelven respaldos deterministas; las comprobaciones validan cada paso.',
      },
      {
        q: '¿Janusly se conecta con agentes MCP?',
        a: 'Sí. Janusly actúa como cliente MCP y servidor MCP.',
      },
      {
        q: '¿La consola de Janusly está en español?',
        a: 'Sí. Consola y sitio se entregan en inglés y español.',
      },
    ],
  },
  footer: {
    ctaTitle: 'Empieza con un workflow que puedas verificar.',
    ctaBody:
      'Revisa el recorrido sin proveedores reales antes de autorizar escrituras sobre un sistema vivo.',
    colProduct: 'Plataforma',
    colResources: 'Recursos',
    colLanguage: 'Idioma',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Seguridad',
    rights: '© 2026 Janusly · janusly.app',
    trademarks: 'Los nombres de producto y logotipos son marcas comerciales de sus propietarios.',
  },
};
